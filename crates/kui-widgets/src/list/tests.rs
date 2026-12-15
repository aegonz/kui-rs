//! The virtual list's tests (design 1.5 §9: 1-9, 12-14, 17), headless.

use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{Input, Pending, Point, Stamp, WheelPhase};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{BUILD, Body, Config, MEASURE, PAINT, PLACE, PROPS, Phases, StateId};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta};

use super::state::{BODY_ROWS, REBASE_ALIGN, REBASE_SPAN, overscan, overscan_for, pitch_floor};
use super::*;
use crate::{Component, OwnCx, ScrollAxes, ScrollModel, Widget};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 512 << 10,
    segments: 1_024,
    runs: 2_048,
    edits: 1_024,
    ids: 2_048,
};

const PITCH: f32 = 20.0;
const GAP: f32 = 2.0;
const VIEW: (u32, u32) = (300, 200);

/// A row's leaf: a pointer target that draws (a segment), so Paint runs on
/// new rows only.
#[derive(PartialEq)]
struct Leaf(u32);

struct LeafBody;

impl Body for LeafBody {}

impl Widget for Leaf {
    type Body = LeafBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER,
            ..MountSpec::new(NodeKind::new(0)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> LeafBody {
        LeafBody
    }
}

fn leaf_row(ui: &mut Ui<'_>, position: u32, (): ()) {
    let _ = ui.add(Leaf(position));
}

/// A row that owns a state: its node's identity carries it.
#[derive(PartialEq)]
struct Owning(u32);

kui_core::state! {
    struct Birth {
        at: Local<u32>,
    }
}

impl Component for Owning {
    const OWNS: bool = true;

    fn view(&self, ui: &mut Ui<'_>) {
        let _ = ui.add(Leaf(self.0));
    }

    fn own(&self, cx: &mut OwnCx<'_>) {
        let at = self.0;
        let _ = cx.state(|cx| Birth { at: cx.local(at) });
    }
}

fn owning_row(ui: &mut Ui<'_>, position: u32, _shift: u32) {
    let _ = ui.add(Owning(position));
}

/// Keys that move every row by `shift` positions: the row at `p` is the
/// item `p + shift`.
fn shifted_key(position: u32, shift: u32) -> u64 {
    u64::from(position) + u64::from(shift)
}

kui_core::state! {
    struct Shift {
        by: Local<u32>,
    }
}

#[derive(PartialEq)]
enum Rows {
    Leaves,
    Owning(StateId<Shift>),
}

#[derive(PartialEq)]
struct Screen {
    list: StateId<ListState>,
    rows: Rows,
    bar: bool,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let list = List::of(self.list).scrollbar(self.bar);
        match self.rows {
            Rows::Leaves => {
                let _ = ui.list(list).row(leaf_row, ()).show();
            }
            Rows::Owning(shift) => {
                let by = *ui.read(&ui.state(shift).by);
                let _ = ui.list(list).row(owning_row, by).keys(shifted_key).show();
            }
        }
    }
}

type Body0 = ListBody<StateId<ListState>, ()>;
type Body1 = ListBody<StateId<ListState>, u32>;

/// The rows a list body named, whichever rows it shows.
fn named_of(phases: &Phases, node: NodeId) -> Option<&Vec<Named>> {
    phases
        .body::<Body0>(node)
        .map(|b| &b.named)
        .or_else(|| phases.body::<Body1>(node).map(|b| &b.named))
}

struct Harness {
    phases: Phases,
    list: StateId<ListState>,
    shift: Option<StateId<Shift>>,
    delta: FrameDelta,
    pending: Pending,
}

fn mount_with(count: u32, pos: ListPos, owning: bool, bar: bool, scale: f32) -> Harness {
    mount_pitched(count, pos, owning, bar, scale, PITCH)
}

fn mount_pitched(
    count: u32,
    pos: ListPos,
    owning: bool,
    bar: bool,
    scale: f32,
    pitch: f32,
) -> Harness {
    mount_full(count, pos, owning, bar, scale, pitch, GAP)
}

fn mount_full(
    count: u32,
    pos: ListPos,
    owning: bool,
    bar: bool,
    scale: f32,
    pitch: f32,
    gap: f32,
) -> Harness {
    let mut unrooted = Phases::unrooted(
        Config {
            nodes: 2_048,
            rows: 512,
            ..Config::default()
        },
        || {},
        |_| {},
    );
    unrooted.set_viewport(VIEW.0, VIEW.1, scale);
    let (themes, list, rows) = {
        let mut lease = unrooted.lease();
        let themes = crate::probe::THEME.install(&mut lease);
        let list = lease.insert_state(|cx| ListState::at(cx, count, pitch, gap, pos));
        let rows = if owning {
            Rows::Owning(lease.insert_state(|cx| Shift { by: cx.local(0) }))
        } else {
            Rows::Leaves
        };
        (themes, list, rows)
    };
    let shift = match rows {
        Rows::Owning(shift) => Some(shift),
        Rows::Leaves => None,
    };
    let phases = unrooted.root(themes.root(Screen { list, rows, bar }));
    let mut h = Harness {
        phases,
        list,
        shift,
        delta: FrameDelta::with_capacity(CAP),
        pending: Pending::new(),
    };
    h.frame();
    h
}

fn mount(count: u32) -> Harness {
    mount_with(count, ListPos::default(), false, false, 1.0)
}

impl Harness {
    fn frame(&mut self) -> Visits {
        self.delta.reset();
        let before = self.phases.visits();
        let frame = self.phases.frame(false, &mut self.delta);
        self.phases.rehover(Instant::now());
        assert_eq!(frame.deferred, 0, "a list frame defers no phase write");
        self.phases.visits().since(before)
    }

    fn write(&mut self, f: impl FnOnce(&mut ListState, &mut kui_core::phase::Marks)) -> Visits {
        self.phases.lease().update(self.list, f);
        self.frame()
    }

    fn input(&mut self, inputs: &[Input]) -> Visits {
        for &input in inputs {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        self.frame()
    }

    /// A wheel moving the content by `dy` points toward the end.
    fn wheel(&mut self, dy: f32) -> Visits {
        let at = Point::new(50.0, 50.0);
        let stamp = Stamp::at(Instant::now());
        self.input(&[
            Input::Move { at, stamp },
            Input::Wheel {
                delta: Point::new(0.0, -dy),
                phase: WheelPhase::Changed,
                stamp,
            },
        ])
    }

    fn body_node(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let mut stack = vec![self.phases.root()];
        while let Some(node) = stack.pop() {
            if named_of(&self.phases, node).is_some() {
                return node;
            }
            stack.extend(nodes.children(node).expect("mounted").iter());
        }
        panic!("no list body")
    }

    fn port_node(&self) -> NodeId {
        let body = self.body_node();
        self.phases
            .nodes()
            .node(body)
            .and_then(|node| node.parent())
            .expect("the body has a port")
    }

    /// The realized rows: position and node, in order.
    fn realized(&self) -> Vec<(u32, NodeId)> {
        let body = self.body_node();
        let named = named_of(&self.phases, body).expect("the body");
        let kids: Vec<NodeId> = self
            .phases
            .nodes()
            .children(body)
            .expect("mounted")
            .iter()
            .collect();
        assert_eq!(kids.len(), named.len(), "one child per named row");
        named.iter().map(|n| n.position).zip(kids).collect()
    }

    fn state<R>(&mut self, f: impl FnOnce(&ListState, &kui_core::phase::Lease<'_>) -> R) -> R {
        let list = self.list;
        let lease = self.phases.lease();
        f(lease.state(list).expect("the list"), &lease)
    }

    /// The drawn total offset, the snapped pitch, the viewport height and
    /// the base.
    fn drawn(&mut self) -> (f64, f64, f64, u32) {
        let scale = self.phases.scale();
        self.state(|st, lease| {
            let shown = st.shown(lease, ScrollAxes::Vertical);
            let pitch = f64::from(state::snap_pitch(*st.pitch.get(lease), scale));
            let base = *st.base.get(lease);
            (
                f64::from(shown.offset[1]) + f64::from(base) * pitch,
                pitch,
                f64::from(shown.viewport.height),
                base,
            )
        })
    }

    /// The realized row holding `node`, if any.
    fn row_of(&self, node: NodeId) -> Option<u32> {
        let rows = self.realized();
        self.phases
            .nodes()
            .ancestors(node)
            .find_map(|n| rows.iter().find(|r| r.1 == n).map(|r| r.0))
    }

    /// The row the viewport shows at `y` points from its top.
    fn row_shown_at(&mut self, y: f32) -> u32 {
        let (total, pitch, _, _) = self.drawn();
        ((total + f64::from(y)) / pitch).floor() as u32
    }

    /// A hit test and a hover at `y` reach the row shown there.
    fn assert_hits(&mut self, y: f32, what: &str) {
        let want = self.row_shown_at(y);
        let at = Point::new(40.0, y);
        let hit = self.phases.hit(at).expect("a row is hit");
        assert_eq!(self.row_of(hit), Some(want), "{what}: the hit at y {y}");
        self.input(&[Input::Move {
            at,
            stamp: Stamp::at(Instant::now()),
        }]);
        let hovered = self.phases.hovered().last().expect("a row is hovered");
        assert_eq!(
            self.row_of(hovered),
            Some(want),
            "{what}: the hover at y {y}"
        );
    }

    /// `true` while the list's drawn position is its top.
    fn at_top(&mut self) -> bool {
        self.state(|st, lease| *st.at_start().get(lease))
    }

    /// Every row the viewport shows is realized, placed at its position
    /// from the base, and laid out (not unmeasured).
    fn assert_no_blank_strip(&mut self, what: &str) {
        let (total, pitch, vh, base) = self.drawn();
        let count = self.state(|st, lease| st.count(lease));
        if count == 0 || vh <= 0.0 {
            return;
        }
        let top = (total / pitch).floor() as u32;
        let bottom = (((total + vh) / pitch).ceil() as u32).min(count);
        let realized = self.realized();
        let pinned: Vec<u32> =
            self.state(|st, lease| st.pins.get(lease).rows().map(|r| r.1).collect());
        assert!(
            realized
                .iter()
                .all(|r| r.0 >= base || pinned.contains(&r.0)),
            "{what}: a window row above the base {base}, outside the body"
        );
        for p in top..bottom {
            let Some(&(_, node)) = realized.iter().find(|r| r.0 == p) else {
                panic!("{what}: row {p} shows (rows {top}..{bottom}) but is not realized");
            };
            let rect = self.phases.rect(node).expect("mounted");
            let y = (f64::from(p) - f64::from(base)) * pitch;
            assert!(
                (f64::from(rect[1]) - y).abs() < 1e-3 && rect[3] > 0.0,
                "{what}: row {p} placed at {rect:?}, not at y {y}"
            );
        }
    }
}

fn lanes(v: Visits) -> [u64; 5] {
    [
        v.lane(BUILD),
        v.lane(MEASURE),
        v.lane(PLACE),
        v.lane(PAINT),
        v.lane(PROPS),
    ]
}

// --- Test 17 and the arithmetic. ---

/// Test 17, per instance: the list's window and a table's smaller one
/// (design 1.5 §3.2) each cover the ring at every pitch they snap to.
#[test]
fn ring_overscan_covers_layer() {
    assert_eq!(
        overscan(Window::LIST, PITCH),
        OVERSCAN,
        "no ring yet: the list's default"
    );
    let table = Window {
        step: 2,
        overscan: 2,
    };
    assert_eq!(overscan(table, PITCH), 2, "no ring yet: the table's");
    for w in [
        Window::LIST,
        table,
        Window {
            step: 7,
            overscan: 1,
        },
    ] {
        for ring in [0.0_f32, 1.0, 64.0, 200.0, 512.0, 4_096.0] {
            for pitch in [1.0_f32, 2.4, 7.5, 12.0, 20.0, 20.4, 33.3, 120.0, 900.0] {
                let o = overscan_for(w, pitch_floor(pitch), ring);
                assert!(o >= w.overscan);
                // At every pitch it snaps to, down as well as up.
                for scale in [1.0_f32, 1.5, 2.0, 3.0] {
                    let drawn = state::snap_pitch(pitch, scale);
                    assert!(
                        f64::from(o + 1 - w.step) * f64::from(drawn) >= f64::from(ring),
                        "{w:?}: O = {o} leaves part of the {ring} pt ring with no row at \
                         pitch {pitch} drawn at {drawn} ({scale}x)"
                    );
                }
            }
        }
    }
}

#[test]
fn the_window_covers_the_visible_rows_and_its_first_moves_by_steps() {
    for (step, o) in [(STEP, OVERSCAN), (2, 2)] {
        for count in [0_u32, 1, 5, 40, 1_000, 10_000_000] {
            for v in [0_u32, 1, 11, 60] {
                for t in (0..count.min(300)).chain(count.saturating_sub(300)..count) {
                    let range = state::window(state::first_for(t, step, o), count, v, o);
                    let shown = t..(t + v).min(count);
                    assert!(
                        range.start <= shown.start && shown.end <= range.end,
                        "count {count}, {v} visible, top {t}: {range:?} misses {shown:?}"
                    );
                    if t > 0 {
                        let before = state::first_for(t - 1, step, o);
                        let now = state::first_for(t, step, o);
                        assert!(now == before || (t.is_multiple_of(step) && now - before <= step));
                    }
                }
            }
        }
    }
    // The base moves with hysteresis and keeps the window inside the body.
    let mut base = 0;
    for first in (0..200_000_u32)
        .step_by(3)
        .chain((0..200_000).rev().step_by(5))
    {
        base = state::rebase(base, first, 1_000_000);
        assert!(base <= first && first - base < REBASE_SPAN);
        assert_eq!(base % REBASE_ALIGN, 0);
        assert!(first - base + 2 * OVERSCAN + 64 <= BODY_ROWS);
    }
    // Near the end the base stays under a window pulled back from the end
    // by the tallest viewport the window holds, and the body covers it.
    let (v_max, o) = state::sizing(Window::LIST, f32::MAX, 1.0);
    for count in [0_u32, 100, 4_096, 8_210, 12_300, 4_096_030, u32::MAX] {
        for t in count.saturating_sub(9_000)..count {
            let first = state::first_for(t, STEP, o);
            let aligned = first - first % REBASE_ALIGN;
            for base in [0, aligned, aligned.saturating_sub(REBASE_ALIGN)] {
                let base = state::rebase(base, first, count);
                for v in [0, 11, 600, v_max] {
                    let w = state::window(first, count, v, o);
                    assert!(
                        w.is_empty() || (base <= w.start && w.end - base <= BODY_ROWS),
                        "count {count}, top {t}, {v} visible: window {w:?} outside the body \
                         from base {base}"
                    );
                }
            }
        }
    }
}

// --- Tests 1-3: flat windows, one row a scroll, steps only. ---

#[test]
fn window_is_flat() {
    let mut seen: Vec<[[u64; 5]; 3]> = Vec::new();
    for count in [1_000_u32, 100_000, 10_000_000] {
        let start = ListPos {
            row: 500,
            within: 0.0,
        };
        let mut h = mount_with(count, start, false, false, 1.0);
        let inside = lanes(h.write(|st, m| {
            st.scroll_by(m, 1.0);
        }));
        let step = lanes(h.write(|st, m| {
            st.scroll_by(m, PITCH * STEP as f32);
        }));
        let jump = lanes(h.write(|st, m| st.scroll_to(m, 300, Align::Top)));
        h.assert_no_blank_strip("after the jump");
        seen.push([inside, step, jump]);
    }
    assert!(
        seen.windows(2).all(|w| w[0] == w[1]),
        "visits differ across counts: {seen:?}"
    );
}

#[test]
fn scroll_in_window_is_one_row() {
    for bar in [false, true] {
        let mut h = mount_with(1_000, ListPos::default(), false, bar, 1.0);
        h.wheel(3.0);
        let v = lanes(h.wheel(3.0));
        let props = if bar { 2 } else { 1 };
        assert_eq!(
            v,
            [0, 0, 0, 0, props],
            "a scroll inside a step runs the port's Props (and the bar's) only"
        );
        let rows = h.delta.rows().len();
        assert_eq!(rows, props as usize, "rows written by an in-window scroll");
    }
}

/// The bar's one-read `bar_props` gives what `bar_extent` and `shown` do,
/// at the top, inside the rows, at the end and past it, on either axis, at
/// a scale that snaps the pitch.
#[test]
fn bar_props_reads_what_the_two_reads_do() {
    let mut h = mount_with(1_000, ListPos::default(), false, true, 1.5);
    for dy in [0.0, 37.0, 5_000.0, 50_000.0] {
        h.wheel(dy);
        for axes in [
            ScrollAxes::Vertical,
            ScrollAxes::Horizontal,
            ScrollAxes::Both,
        ] {
            h.state(|st, lease| {
                let one = st.bar_props(lease, axes);
                let two = (st.bar_extent(lease), st.shown(lease, axes).fraction);
                assert_eq!(one, two, "after a {dy} pt wheel, {axes:?}");
            });
        }
    }
}

#[test]
fn first_moves_by_steps_only() {
    let mut h = mount(1_000);
    let mut builds = 0;
    let firsts = |h: &mut Harness| h.state(|st, lease| *st.first.get(lease));
    let mut last = firsts(&mut h);
    let rows = 40;
    for _ in 0..(rows * 4) {
        let v = h.write(|st, m| {
            st.scroll_by(m, PITCH / 4.0);
        });
        let first = firsts(&mut h);
        if v.lane(BUILD) > 0 {
            builds += 1;
            assert_ne!(first, last, "a Build ran with no step");
        } else {
            assert_eq!(first, last);
        }
        last = first;
    }
    // From row 0, `first` stays 0 until the top row passes the overscan.
    let steps = (rows - OVERSCAN) / STEP;
    assert_eq!(builds, steps, "{rows} rows scrolled build once a step");
}

// --- Tests 4-7: no blank strip, the end, the first frame. ---

#[test]
fn no_blank_strip_any_speed() {
    let mut h = mount(100_000);
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let vh = VIEW.1 as f32;
    let mut moved = 0;
    for i in 0..10_000 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let unit = (seed >> 11) as f32 / (1_u64 << 53) as f32;
        let dy = (unit * 2.0 - 1.0) * 10.0 * vh;
        let before = h.drawn().0;
        h.wheel(dy);
        let after = h.drawn().0;
        if after != before {
            moved += 1;
        }
        h.assert_no_blank_strip(&format!("frame {i}, wheel {dy}"));
    }
    assert!(moved > 9_000, "the wheel moved the list on {moved} frames");
    // From near the end, at 1.5x, a pitch off the grid: drift down to the
    // end (the base held at its cap), then back up through re-bases.
    let near_end = ListPos {
        row: 95_000,
        within: 3.0,
    };
    let mut h = mount_pitched(100_000, near_end, false, false, 1.5, 20.3);
    let mut bases = Vec::new();
    let mut ends = 0;
    for i in 0..3_000 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let unit = (seed >> 11) as f32 / (1_u64 << 53) as f32;
        let drift = if i < 1_500 { 0.9 } else { 1.1 };
        let dy = (unit * 2.0 - drift) * 10.0 * vh;
        h.wheel(dy);
        let (at, pitch, view, base) = h.drawn();
        // The last row ends a gap short of the count's pitches.
        if at + view >= 100_000.0 * pitch - f64::from(GAP) - 1.0 {
            ends += 1;
        }
        bases.push(base);
        h.assert_no_blank_strip(&format!("near the end, frame {i}, wheel {dy}"));
    }
    bases.dedup();
    assert!(ends > 100, "the run reached the end on {ends} frames");
    assert!(bases.len() > 2, "the run re-based: {bases:?}");
}

#[test]
fn viewport_grow_at_end() {
    let mut h = mount(1_000);
    h.write(|st, m| st.set_fraction(m, 1.0));
    h.assert_no_blank_strip("at the end");
    h.phases.set_viewport(VIEW.0, VIEW.1 * 4, 1.0);
    h.frame();
    h.assert_no_blank_strip("grown by 3 viewports at the end");
    h.phases.set_viewport(VIEW.0, VIEW.1, 1.0);
    h.frame();
    h.assert_no_blank_strip("shrunk back");
    // Past a re-base: the window pulled back from the end stays in the body,
    // where the top rows take hits.
    for count in [8_210_u32, 4_096_030] {
        let end = ListPos {
            row: count - 1,
            within: 0.0,
        };
        let mut h = mount_with(count, end, false, false, 1.0);
        h.assert_no_blank_strip("opened at the end");
        h.assert_hits(5.0, "opened at the end");
        h.phases.set_viewport(VIEW.0, VIEW.1 * 4, 1.0);
        h.frame();
        h.assert_no_blank_strip("grown by 3 viewports at the end");
        h.assert_hits(5.0, "grown at the end");
        let (_, _, _, base) = h.drawn();
        assert!(base > 0, "{count} rows: the list re-based");
    }
}

#[test]
fn no_blank_strip_at_a_pitch_that_snaps_down() {
    // 2.4 points draws at 2 at 1x: a fifth more rows show than the pitch
    // asked for says.
    for (scale, pitch) in [(1.0_f32, 2.4_f32), (2.0, 2.2), (1.0, 20.4)] {
        let start = ListPos {
            row: 500,
            within: 0.0,
        };
        let mut h = mount_full(2_000, start, false, false, scale, pitch, 0.0);
        h.assert_no_blank_strip(&format!("pitch {pitch} at {scale}x"));
        h.wheel(pitch * 3.0);
        h.assert_no_blank_strip(&format!("pitch {pitch} at {scale}x, scrolled"));
    }
}

#[test]
fn top_follows_a_viewport_change() {
    // 30 rows of 20: 598 points, under a viewport grown to 800.
    let mut h = mount(30);
    assert!(h.at_top());
    h.write(|st, m| st.set_fraction(m, 1.0));
    assert!(!h.at_top(), "scrolled to the end");
    h.phases.set_viewport(VIEW.0, VIEW.1 * 4, 1.0);
    h.frame();
    assert!(h.at_top(), "the rows now fit: drawn at the top");
    h.phases.set_viewport(VIEW.0, VIEW.1, 1.0);
    h.frame();
    assert!(!h.at_top(), "back to the stored position past the top");
}

#[test]
fn short_lists_show_every_row() {
    for count in [0_u32, 1, 3, 9] {
        let mut h = mount(count);
        let rows: Vec<u32> = h.realized().iter().map(|r| r.0).collect();
        assert_eq!(rows, (0..count).collect::<Vec<_>>(), "{count} rows");
        assert!(h.at_top());
        let before = h.drawn().0;
        h.wheel(30.0);
        assert_eq!(
            h.drawn().0,
            before,
            "{count} rows fit: the wheel moves nothing"
        );
        h.assert_no_blank_strip(&format!("{count} rows"));
    }
}

#[test]
fn writers_reach_their_rows() {
    let mut h = mount(1_000);
    let (pitch, gap, vh) = (f64::from(PITCH), f64::from(GAP), f64::from(VIEW.1));
    h.write(|st, m| st.scroll_to(m, 500, Align::Center));
    assert_eq!(h.drawn().0, 500.0 * pitch - (vh - (pitch - gap)) / 2.0);
    h.write(|st, m| st.scroll_to(m, 500, Align::Bottom));
    assert_eq!(h.drawn().0, 500.0 * pitch + pitch - gap - vh);
    h.write(|st, m| st.scroll_to(m, 500, Align::Top));
    assert_eq!(h.drawn().0, 500.0 * pitch);
    // A reveal shows the row and its margin, the least move; a margin
    // larger than fits is capped, so the row shows and a second reveal
    // does not move.
    for margin in [0_u32, 2, 50, u32::MAX] {
        for p in [480_u32, 520, 900, 3] {
            let mut moved = false;
            h.write(|st, m| moved = st.reveal(m, p, margin));
            let (total, ..) = h.drawn();
            let top = f64::from(p) * pitch;
            assert!(
                top >= total && top + pitch - gap <= total + vh,
                "reveal {p} with margin {margin}: row at {top}, viewport at {total}"
            );
            let mut again = true;
            h.write(|st, m| again = st.reveal(m, p, margin));
            assert!(
                !again,
                "reveal {p} with margin {margin} moved twice (moved {moved})"
            );
        }
    }
    // A count dropped under the position pulls it back to the new end.
    h.write(|st, m| st.set_fraction(m, 1.0));
    h.write(|st, m| st.set_count(m, 100));
    let (total, ..) = h.drawn();
    assert_eq!(total, 100.0 * pitch - gap - vh);
    h.assert_no_blank_strip("the count dropped under the position");
    // Before the first place, a reveal top-aligns the row less its margin.
    let id = h
        .phases
        .lease()
        .insert_state(|cx| ListState::new(cx, 1_000, PITCH, GAP));
    let mut lease = h.phases.lease();
    lease.update(id, |st: &mut ListState, m| {
        assert!(st.reveal(m, 500, 2));
    });
    let pos = lease.state(id).expect("the list").pos(&lease);
    assert_eq!(pos.row, 498, "unplaced: the row less its margin at the top");
}

#[test]
fn first_frame_shows_rows() {
    let mut h = mount(1_000);
    h.assert_no_blank_strip("frame 1");
    assert!(!h.realized().is_empty());
    let restored = ListPos {
        row: 700,
        within: 5.0,
    };
    let mut h = mount_with(1_000, restored, false, false, 1.0);
    assert_eq!(h.state(|st, lease| st.pos(lease)), restored);
    h.assert_no_blank_strip("a restored position on frame 1");
    let (total, ..) = h.drawn();
    assert_eq!(total, 700.0 * f64::from(PITCH) + 5.0);
}

#[test]
fn end_clamp_exact_10m() {
    for (scale, pitch, gap) in [
        (1.0_f32, PITCH, GAP),
        (1.5, PITCH, GAP),
        (2.0, PITCH, GAP),
        (1.0, 20.3, 1.3),
        (1.5, 20.3, 1.3),
        (2.0, 20.3, 1.3),
    ] {
        let count = 10_000_000;
        let mut h = mount_full(count, ListPos::default(), false, false, scale, pitch, gap);
        h.write(|st, m| st.set_fraction(m, 1.0));
        let (total, pitch, vh, base) = h.drawn();
        let last = h
            .realized()
            .into_iter()
            .find(|r| r.0 == count - 1)
            .expect("the last row is realized");
        let rect = h.phases.rect(last.1).expect("mounted");
        let bottom = f64::from(rect[1]) + f64::from(rect[3]);
        let view_bottom = total - f64::from(base) * pitch + vh;
        assert!(
            (bottom - view_bottom).abs() <= 1.0 / f64::from(scale),
            "at {scale}x the last row ends at {bottom}, the viewport at {view_bottom}"
        );
        // More wheel at the end moves nothing and declines it (a move of
        // 0, so the page gets the wheel).
        let before = h.drawn().0;
        h.wheel(50.0);
        assert_eq!(h.drawn().0, before);
        for _ in 0..3 {
            let mut moved = f32::NAN;
            h.write(|st, m| moved = st.scroll_by(m, 50.0));
            assert!(
                moved == 0.0,
                "at {scale}x pitch {pitch} gap {gap}: a wheel at the end moved {moved}"
            );
        }
        h.assert_no_blank_strip("at the end of 10,000,000 rows");
    }
}

// --- Tests 8-9: re-base and hits. ---

#[test]
fn rebase_keeps_glass() {
    for (scale, asked) in [
        (1.0_f32, 20.3_f32),
        (1.5, 20.3),
        (2.0, 20.3),
        (1.5, 30.7),
        (2.0, 44.1),
    ] {
        let start = ListPos {
            row: REBASE_SPAN - 40,
            within: 7.25,
        };
        // A pitch off the device grid: snapped where read.
        let mut h = mount_pitched(100_000, start, false, false, scale, asked);
        let mut bases = Vec::new();
        for _ in 0..40 {
            h.write(|st, m| {
                st.scroll_by(m, asked * 1.5 + 0.3);
            });
            let (total, pitch, _, base) = h.drawn();
            bases.push(base);
            let port = h.port_node();
            let offset = f64::from(h.phases.child_offset(port)[1]);
            for (p, node) in h.realized() {
                let rect = h.phases.rect(node).expect("mounted");
                let glass = f64::from(rect[1]) + offset;
                // Snapped, within half a device pixel of the exact place,
                // at any base. Coordinates in the body stay under 12,288
                // pitches: the grid holds to an `f32` step there.
                let f32_step = f64::from(f32::EPSILON) * f64::from(BODY_ROWS) * pitch;
                let want = f64::from(p) * pitch - total;
                assert!(
                    (glass - want).abs() <= 0.5 / f64::from(scale) + f32_step,
                    "at {scale}x pitch {asked} base {base}: row {p} on glass at {glass}, not near {want}"
                );
                let device = glass * f64::from(scale);
                assert!(
                    (device - device.round()).abs() <= f32_step * f64::from(scale),
                    "at {scale}x pitch {asked} base {base}: row {p} off the device grid at {glass}"
                );
            }
        }
        assert!(
            bases.windows(2).any(|w| w[0] != w[1]),
            "the run re-based: {bases:?}"
        );
    }
}

#[test]
fn rows_hit_after_scroll() {
    let mut h = mount(10_000);
    let viewport = VIEW.1 as f32;
    for (what, by) in [
        ("3 viewports", 3.0 * viewport),
        ("4,000 rows", 4_000.0 * PITCH),
        ("5,000 rows more, past a re-base", 5_000.0 * PITCH),
    ] {
        h.write(|st, m| {
            st.scroll_by(m, by);
        });
        for y in [3.0_f32, 55.0, 190.0] {
            h.assert_hits(y, what);
        }
    }
    assert!(h.drawn().3 > 0, "the last scroll re-based");
}

// --- Tests 12-13: state follows keys; pins. ---

/// Each realized row's item (position plus shift) and node.
fn items(h: &mut Harness, shift: u32) -> Vec<(u32, NodeId)> {
    h.realized()
        .into_iter()
        .map(|(p, node)| (p + shift, node))
        .collect()
}

#[test]
fn list_state_follows_key() {
    let mut h = mount_with(1_000, ListPos::default(), true, false, 1.0);
    let before = items(&mut h, 0);
    // A step: the rows still realized keep their nodes (and the states
    // their components own).
    h.write(|st, m| {
        st.scroll_by(m, PITCH * STEP as f32 * 3.0 + PITCH * OVERSCAN as f32);
    });
    let stepped = items(&mut h, 0);
    let kept = before
        .iter()
        .filter(|b| stepped.iter().any(|s| s.0 == b.0))
        .count();
    assert!(kept > 0, "the step kept some rows");
    for (item, node) in &before {
        if let Some(now) = stepped.iter().find(|s| s.0 == *item) {
            assert_eq!(now.1, *node, "item {item} kept its node through a step");
        }
    }
    // A reorder: every item moves up 3 positions, and keeps its node.
    let shift_id = h.shift.expect("owning rows");
    h.phases
        .lease()
        .update(shift_id, |s: &mut Shift, m| s.by.set(m, 3));
    h.frame();
    let moved = items(&mut h, 3);
    let mut same = 0;
    for (item, node) in &stepped {
        if let Some(now) = moved.iter().find(|m| m.0 == *item) {
            assert_eq!(now.1, *node, "item {item} kept its node through a reorder");
            same += 1;
        }
    }
    assert!(same > 0, "the reorder kept some items realized");
}

#[test]
fn pinned_row_survives_a_scroll_away_and_back() {
    let mut h = mount_with(1_000, ListPos::default(), true, false, 1.0);
    let (p, node) = h.realized()[2];
    h.write(|st, m| assert!(st.pin(m, u64::from(p), p)));
    h.write(|st, m| st.scroll_to(m, 600, Align::Top));
    let kept = h.realized().into_iter().find(|r| r.0 == p);
    assert_eq!(
        kept.map(|r| r.1),
        Some(node),
        "the pinned row kept its node"
    );
    h.write(|st, m| st.scroll_to(m, 0, Align::Top));
    assert_eq!(
        h.realized().into_iter().find(|r| r.0 == p).map(|r| r.1),
        Some(node)
    );
    // Unpinned out of view, it unmounts.
    h.write(|st, m| st.scroll_to(m, 600, Align::Top));
    h.write(|st, m| st.unpin(m, u64::from(p)));
    assert!(h.realized().iter().all(|r| r.0 != p));
    // At most PINS pins.
    h.write(|st, m| {
        for key in 0..PINS as u32 {
            assert!(st.pin(m, u64::from(key), key));
        }
        assert!(!st.pin(m, 99, 99), "a fifth pin is refused");
        assert!(st.pin(m, 0, 0), "a pinned key pins again");
    });
}

#[test]
fn a_pin_follows_its_key_through_a_reorder() {
    let mut h = mount_with(1_000, ListPos::default(), true, false, 1.0);
    // Item 10 (key 10 at position 10, no shift yet) is pinned, then
    // scrolled away.
    let item = 10_u32;
    let node = h
        .realized()
        .into_iter()
        .find(|r| r.0 == item)
        .expect("shown")
        .1;
    h.write(|st, m| assert!(st.pin(m, u64::from(item), item)));
    h.write(|st, m| st.scroll_to(m, 600, Align::Top));
    let at = |h: &mut Harness, p: u32| h.realized().into_iter().find(|r| r.0 == p).map(|r| r.1);
    assert_eq!(at(&mut h, item), Some(node));
    let (_, pitch, _, base) = h.drawn();
    let rect = h.phases.rect(node).expect("mounted");
    assert_eq!(
        f64::from(rect[1]),
        (f64::from(item) - f64::from(base)) * pitch,
        "the pinned row sits at its position"
    );
    // Every item moves up 3 positions. Re-pinned at its new position, the
    // row keeps its node there.
    let shift = h.shift.expect("owning rows");
    h.phases
        .lease()
        .update(shift, |s: &mut Shift, m| s.by.set(m, 3));
    h.write(|st, m| assert!(st.pin(m, u64::from(item), item - 3)));
    assert_eq!(
        at(&mut h, item - 3),
        Some(node),
        "re-pinned, the row moved with its key"
    );
    assert_eq!(at(&mut h, item), None);
    // Moved again but not re-pinned: the stale pin drops its row rather
    // than show another item under its node.
    h.phases
        .lease()
        .update(shift, |s: &mut Shift, m| s.by.set(m, 5));
    h.frame();
    assert!(
        h.realized().iter().all(|r| r.1 != node),
        "a stale pin's row is dropped"
    );
    // Re-pinned, then the count drops under it: dropped.
    h.write(|st, m| assert!(st.pin(m, u64::from(item), item - 5)));
    assert!(h.realized().iter().any(|r| r.0 == item - 5));
    h.write(|st, m| st.set_count(m, 4));
    assert!(h.realized().iter().all(|r| r.0 < 4));
}

#[test]
fn a_step_moves_no_kept_row() {
    // A window of more than 32 rows has a hit index over them. A step that
    // moved its kept rows would shift the index for each, one leaf a place
    // (F-187); one that drops and adds rows only rebuilds it.
    // The same with a row kept on each side of the window.
    let step = PITCH * STEP as f32;
    let mut leaves = Vec::new();
    for (dy, kept) in [(step, false), (-step, false), (step, true), (-step, true)] {
        let start = ListPos {
            row: 500,
            within: 0.0,
        };
        let mut h = mount_with(1_000, start, false, false, 1.0);
        h.phases.set_viewport(VIEW.0, VIEW.1 * 4, 1.0);
        h.frame();
        if kept {
            h.write(|st, m| assert!(st.pin(m, 300, 300) && st.pin(m, 700, 700)));
            let rows = h.realized();
            let ends = (rows.first().map(|r| r.0), rows.last().map(|r| r.0));
            assert_eq!(ends, (Some(300), Some(700)), "in the order of positions");
        }
        assert!(h.realized().len() > 32, "the rows are indexed");
        h.assert_hits(55.0, "before the step");
        let v = h.write(|st, m| {
            st.scroll_by(m, dy);
        });
        assert!(v.lane(BUILD) > 0, "a step");
        h.assert_hits(55.0, "after the step");
        leaves.push(v.index_leaves());
    }
    eprintln!("index leaves written, forward and back, then beside kept rows: {leaves:?}");
    assert!(
        leaves[0] <= leaves[1],
        "a forward step wrote {} index leaves, a backward one {}",
        leaves[0],
        leaves[1]
    );
    // Beside the kept rows a step rebuilds an index two rows longer.
    assert!(leaves[2] <= leaves[0] + 2 && leaves[3] <= leaves[1] + 2);
}

// --- The bench's frames (`ab.rs`): each checks its own visits. ---

#[test]
fn ab_list_frames_hold_their_checks() {
    use super::ab::{ListLoad, ListStep};
    for count in [1_000_u32, 100_000, 10_000_000] {
        let mut seen = Vec::new();
        for step in [ListStep::InWindow, ListStep::Step, ListStep::Jump] {
            let mut load = ListLoad::new(step, count);
            let first = lanes(load.frame());
            for _ in 0..15 {
                assert_eq!(lanes(load.frame()), first, "{step:?} at {count} rows");
            }
            seen.push(first);
        }
        eprintln!("{count} rows: in-window, step, jump visits {seen:?}");
    }
    let mut load = ListLoad::new(ListStep::Fling, 100_000);
    for _ in 0..1_500 {
        let _ = load.frame();
    }
}
