//! Zero-allocation proof for `NumField` stepping and live app writes (`MT-23`,
//! `RD §1.3`: "0 allocations per step").
//!
//! Separate integration test binary so it installs `kui-counters`' counting
//! global allocator cleanly with a positive control proving the counter sees
//! real heap allocations.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_counters::alloc::{Counting, Snapshot};

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text as InputText,
};
use kui_core::node::NodeId;
use kui_core::numeric::{Fixed, Step, Steps};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, Lens, MEASURE, PAINT, PLACE, PROPS, Phases, StateId,
    TextConfig,
};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextShaping, TextStyle};
use kui_widgets::{Component, NumField, NumFieldBody, NumFieldState, Theme, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

const fn fx(raw: i64, scale: u8) -> Fixed {
    Fixed::new(raw, scale)
}

fn two_tier_steps() -> Steps {
    Steps::try_new(&[
        Step {
            from: fx(0, 2),
            step: fx(5, 2),
        },
        Step {
            from: fx(300, 2),
            step: fx(10, 2),
        },
    ])
    .expect("two-tier steps")
}

kui_core::state! {
    struct AllocTicket {
        limit: NumFieldState,
        commits: Local<u64>,
        last: Local<Fixed>,
    }
}

fn record_commit(cx: &mut ActionCx<'_>, st: StateId<AllocTicket>, (): (), value: Fixed) {
    cx.update(st, |s, marks| {
        s.commits.edit(marks, |n| *n += 1);
        s.last.set(marks, value);
    });
}

#[derive(PartialEq)]
struct AllocView {
    st: StateId<AllocTicket>,
    style: StyleId,
}

impl Component for AllocView {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(
            NumField::of(AllocTicket::limit(self.st), self.style)
                .steps(two_tier_steps())
                .clamp(fx(5, 2), fx(999_999, 2))
                .stepper(true)
                .on_commit(Action::new(self.st, (), record_commit)),
        );
    }
}

fn wait_for_numeric(phases: &mut Phases, style: StyleId) {
    let engine = phases.text_mut().expect("text engine");
    kui_text::testing::wait_for_numeric_worker(
        &library(),
        || {
            engine.drain_numeric();
            engine.numeric(style).map(|_| ())
        },
        "numeric table did not land",
    );
}

fn bounds_of(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, width, height] = phases.rect(node).expect("rect");
    let (mut x, mut y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("rect");
        x += rect[0];
        y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    [x, y, x + width, y + height]
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            out.push(node);
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

fn key_named(named: NamedKey, modifiers: Modifiers, now: Instant) -> Input {
    Input::Key {
        key: Key::Named(named),
        scancode: None,
        pressed: true,
        repeat: false,
        modifiers,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(now),
    }
}

type AllocBody = NumFieldBody<
    Lens<AllocTicket, NumFieldState>,
    Steps,
    Action<AllocTicket, (), Fixed>,
    bool,
    bool,
>;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single-threaded global counting allocator test covering controls, steps, clicks, and app writes"
)]
fn numfield_zero_allocations_per_step_and_app_write() {
    // Positive control: prove the global counting allocator observes real heap allocations.
    let (probe_allocs, boxed) = allocations(|| Box::new(0xdead_beef_u64));
    assert!(
        probe_allocs >= 1,
        "positive control failed: counting allocator saw {probe_allocs} allocs for Box::new"
    );
    drop(boxed);

    let mut declared = DeclaredStyles::new();
    let style = declared.declare(
        &TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible)
            .shaping(TextShaping::Numeric),
    );
    let cfg = Config {
        nodes: 128,
        rows: 32,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));

    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 120, 2.0);
    let (st, themes) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| AllocTicket {
            limit: NumFieldState::new(cx, fx(295, 2)),
            commits: cx.local(0),
            last: cx.local(fx(295, 2)),
        });
        (st, themes)
    };
    let mut phases = unrooted.root(themes.root(AllocView { st, style }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();

    // Cold frame (positive control: allocates > 0).
    let (cold_allocs, _) = allocations(|| {
        delta.reset();
        phases.frame(true, &mut delta)
    });
    assert!(
        cold_allocs > 0,
        "cold frame positive control should allocate"
    );

    // Wait for TL4 NumericFace table to land and warm all digit/sign glyph slots.
    wait_for_numeric(&mut phases, style);
    let field = nodes_of::<AllocBody>(&phases)[0];
    phases.lease().focus(Some(field));
    // Warm digits 0..=9 and '.' into the window's LocalSlots cache before counting.
    phases.lease().update(st, |s, marks| {
        s.limit.set(marks, fx(1_234_567_890, 2));
    });
    delta.reset();
    let _ = phases.frame(false, &mut delta);
    phases.lease().update(st, |s, marks| {
        s.limit.set(marks, fx(295, 2));
    });
    delta.reset();
    let _ = phases.frame(false, &mut delta);
    // One warm Up + Down step so queue/pending pools are already initialized.
    let now = Instant::now();
    pending.push(key_named(NamedKey::ArrowUp, Modifiers::NONE, now));
    phases.dispatch(&mut pending, now);
    delta.reset();
    let _ = phases.frame(false, &mut delta);
    pending.push(key_named(NamedKey::ArrowDown, Modifiers::NONE, now));
    phases.dispatch(&mut pending, now);
    delta.reset();
    let _ = phases.frame(false, &mut delta);

    // 1. Arrow Up / Down & Shift x5 across 20 brand-new unseen prices: EXACT 0 allocs!
    let mut t = Instant::now();
    for step_idx in 0..20 {
        t += Duration::from_millis(16);
        let (key, mods) = match step_idx % 4 {
            0 => (NamedKey::ArrowUp, Modifiers::NONE),
            1 => (NamedKey::ArrowUp, Modifiers::SHIFT),
            2 => (NamedKey::ArrowUp, Modifiers::NONE),
            _ => (NamedKey::ArrowDown, Modifiers::NONE),
        };
        let before_visits = phases.visits();
        let (allocs, frame) = allocations(|| {
            pending.push(key_named(key, mods, t));
            phases.dispatch(&mut pending, t);
            delta.reset();
            phases.frame(false, &mut delta)
        });
        let visits = phases.visits().since(before_visits);
        assert_eq!(
            allocs, 0,
            "step {step_idx} allocated {allocs} times (expected exact 0)"
        );
        assert_eq!(frame.deferred, 0);
        assert_eq!(
            phases.paint_stats().over_reserve,
            0,
            "over_reserve must stay 0"
        );
        assert_eq!(
            phases.paint_stats().chunk_moves,
            0,
            "chunk_moves must stay 0"
        );
        assert_eq!(visits.lane(BUILD), 0);
        assert_eq!(visits.lane(MEASURE), 0);
        assert_eq!(visits.lane(PLACE), 0);
        assert_eq!(visits.lane(PAINT), 1);
        assert_eq!(visits.lane(PROPS), 0);
    }

    // 2. Stepper `+` and `-` pointer clicks: EXACT 0 allocs! Each click
    // steps (one commit, the value alternates), so a click that misses the
    // keys fails here rather than passing as a caret click.
    let b = bounds_of(&phases, field);
    let mid_y = 0.5 * (b[1] + b[3]);
    let plus_pt = Point::new(b[2] - 14.0, mid_y);
    let minus_pt = Point::new(b[2] - 42.0, mid_y);
    for click_idx in 0..10 {
        let pt = if click_idx % 2 == 0 {
            plus_pt
        } else {
            minus_pt
        };
        t += Duration::from_millis(16);
        let (commits_before, value_before) = {
            let lease = phases.lease();
            let state = lease.state(st).unwrap();
            (*state.commits.get(&lease), state.limit.committed(&lease))
        };
        let before_visits = phases.visits();
        let (allocs, frame) = allocations(|| {
            pending.push(Input::Down {
                button: Pointer::Primary,
                at: pt,
                modifiers: Modifiers::NONE,
                stamp: Stamp::at(t),
            });
            pending.push(Input::Up {
                button: Pointer::Primary,
                at: pt,
                modifiers: Modifiers::NONE,
                stamp: Stamp::at(t),
            });
            phases.dispatch(&mut pending, t);
            delta.reset();
            phases.frame(false, &mut delta)
        });
        let visits = phases.visits().since(before_visits);
        assert_eq!(
            allocs, 0,
            "stepper click {click_idx} allocated {allocs} times (expected exact 0)"
        );
        assert_eq!(frame.deferred, 0);
        assert_eq!(phases.paint_stats().over_reserve, 0);
        assert_eq!(phases.paint_stats().chunk_moves, 0);
        assert_eq!(visits.lane(PAINT), 1, "stepper click {click_idx} repaints");
        let (commits_after, value_after, last) = {
            let lease = phases.lease();
            let state = lease.state(st).unwrap();
            (
                *state.commits.get(&lease),
                state.limit.committed(&lease),
                *state.last.get(&lease),
            )
        };
        assert_eq!(
            commits_after,
            commits_before + 1,
            "stepper click {click_idx} commits once"
        );
        assert_ne!(value_after, value_before, "stepper click {click_idx} steps");
        assert_eq!(last, value_after, "the commit carries the stepped value");
    }

    // 3. Live app writes via NumFieldState::set: EXACT 0 allocs, Paint-only!
    for i in 0..20_i64 {
        let price = fx(1200 + i * 10, 2);
        let before_visits = phases.visits();
        let (allocs, frame) = allocations(|| {
            phases.lease().update(st, |s, marks| {
                s.limit.set(marks, price);
            });
            delta.reset();
            phases.frame(false, &mut delta)
        });
        let visits = phases.visits().since(before_visits);
        assert_eq!(
            allocs, 0,
            "app write {i} allocated {allocs} times (expected exact 0)"
        );
        assert_eq!(frame.deferred, 0);
        assert_eq!(phases.paint_stats().over_reserve, 0);
        assert_eq!(phases.paint_stats().chunk_moves, 0);
        assert_eq!(visits.lane(BUILD), 0);
        assert_eq!(visits.lane(MEASURE), 0);
        assert_eq!(visits.lane(PLACE), 0);
        assert_eq!(visits.lane(PAINT), 1);
        assert_eq!(visits.lane(PROPS), 0);
    }
}
