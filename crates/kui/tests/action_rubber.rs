//! `MT-21` `RUBBER` theme + `MotionMode::Off` integration proof (`RD:644-645`,
//! `RD:1021`):
//! - Refusal shows `State::Refused` in the pad's own finish and clears at
//!   `refused_at + flash` (1 Paint on, 1 Paint off, `0` B/M/P) with `RUBBER`
//!   installed and under `MotionMode::Off`.
//! - A blocked `negative` pad pressed and refused changes its records for
//!   `flash` under `RUBBER` and `MotionMode::Off`, even though `RUBBER`'s
//!   `EffectSet`s are all `NONE`.
//! - A hold on a blocked or refused `RUBBER` pad stays within reserve (`0`
//!   `over_reserve`, `0` `chunk_moves`), and ADD's full-width hold fill keeps
//!   square trailing corners (`[13, 0, 0, 13]`) and leaves its 1 pt seam
//!   visible.

#![cfg(feature = "default-theme")]

use std::time::{Duration, Instant};

use kui::core::anim::MotionMode;
use kui::core::cells::Local;
use kui::core::input::{
    Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text as InputText,
};
use kui::core::node::{CatalogId, NodeId, NodeKind};
use kui::core::phase::{Action, ActionCx, BUILD, Config, MEASURE, PAINT, PLACE, Phases, StateId};
use kui::core::time::FrameInstant;
use kui::core::visits::Visits;
use kui::records::{DeltaCapacity, FrameDelta, QuadRec};
use kui::widgets::dashboard;
use kui::widgets::{
    ActionBay, ActionBayState, ActionPad, Component, Finish, Hold, Holds, Ui, refuse,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
};

const MS: Duration = Duration::from_millis(1);
const FLASH: Duration = Duration::from_millis(250);
// The action pad's kind: the dashboard catalog's local 0x81.
const KIND_ACTION_PAD: u16 = NodeKind::of(CatalogId::DASHBOARD, 0x81).get();

fn step_frame(phases: &mut Phases, full: bool, at: Instant, delta: &mut FrameDelta) -> Visits {
    let before = phases.visits();
    let _ = phases.frame_sampled(full, at, delta);
    phases.visits().since(before)
}

kui::core::state! {
    struct RubberForm {
        bay: ActionBayState,
        holds: Holds,
        plus_blocked: Local<bool>,
        minus_blocked: Local<bool>,
        plus_refused: Local<Option<FrameInstant>>,
        minus_refused: Local<Option<FrameInstant>>,
        minus_fires: Local<u32>,
    }
}

fn on_minus_press(cx: &mut ActionCx<'_>, st: StateId<RubberForm>, (): (), at: FrameInstant) {
    cx.update(st, |t, marks| {
        t.minus_fires.edit(marks, |n| *n += 1);
        if *t.minus_blocked.current() {
            refuse(&mut t.minus_refused, marks, at);
        }
    });
}

#[inline(never)]
fn hold_at(t: &RubberForm, slot: u32) -> &Local<Hold> {
    t.holds.at(slot)
}

#[derive(PartialEq)]
struct RubberBay {
    st: StateId<RubberForm>,
}

impl Component for RubberBay {
    fn view(&self, ui: &mut Ui<'_>) {
        let plus_hold = kui::core::phase::LensAt::new(self.st, hold_at, 0);
        let plus = ActionPad::positive()
            .blocked(RubberForm::plus_blocked(self.st))
            .hold(plus_hold)
            .refused(RubberForm::plus_refused(self.st), FLASH);
        let minus_pad = ActionPad::negative()
            .blocked(RubberForm::minus_blocked(self.st))
            .refused(RubberForm::minus_refused(self.st), FLASH)
            .on_press(Action::new(self.st, (), on_minus_press));
        ui.add(
            ActionBay::new(RubberForm::bay(self.st))
                .pad(plus)
                .pad(minus_pad),
        );
    }
}

fn bounds_of(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, width, height] = phases.rect(node).expect("laid out");
    let (mut origin_x, mut origin_y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("laid out");
        origin_x += rect[0];
        origin_y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    [origin_x, origin_y, width, height]
}

fn segment_quads(delta: &FrameDelta, node: NodeId) -> Vec<QuadRec> {
    delta
        .segments()
        .iter()
        .filter(|s| s.id.index() == node.index())
        .flat_map(|s| delta.runs_of(s).iter())
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .flatten()
        .copied()
        .collect()
}

fn find_pads(phases: &Phases) -> (NodeId, NodeId) {
    let target = NodeKind::new(KIND_ACTION_PAD);
    let nodes = phases.nodes();
    let mut pads = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(id) = stack.pop() {
        if let Some(node) = nodes.node(id)
            && node.kind() == target
        {
            pads.push(id);
        }
        let kids: Vec<NodeId> = nodes.children(id).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    assert_eq!(pads.len(), 2);
    (pads[0], pads[1])
}

fn setup_rubber() -> (Phases, StateId<RubberForm>, NodeId, NodeId) {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(280, 100, 1.0);
    let themes = kui::theme_rubber::THEME
        .install_with(&mut unrooted.lease(), &[&kui::widgets::dashboard::CATALOG]);
    let st = unrooted.lease().insert_state(|cx| RubberForm {
        bay: ActionBayState::new(cx),
        holds: Holds::new(cx, 2),
        plus_blocked: cx.local(false),
        minus_blocked: cx.local(true),
        plus_refused: cx.local(None),
        minus_refused: cx.local(None),
        minus_fires: cx.local(0),
    });
    let mut phases = unrooted.root(themes.root(RubberBay { st }));
    phases.lease().set_motion_mode(MotionMode::Off);
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, Instant::now(), &mut delta);
    let (plus, minus) = find_pads(&phases);
    (phases, st, plus, minus)
}

#[test]
fn blocked_negative_pad_refusal_and_hold_work_under_rubber_and_motion_off() {
    let (mut phases, st, _plus, minus) = setup_rubber();
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    let _ = step_frame(&mut phases, true, t0, &mut delta);

    let minus_blocked_quads = segment_quads(&delta, minus);
    assert!(!minus_blocked_quads.is_empty());

    // Click blocked negative pad under RUBBER + MotionMode::Off -> handler refuses it.
    let [sx, sy, sw, sh] = bounds_of(&phases, minus);
    let pt = Point::new(sx + 0.5 * sw, sy + 0.5 * sh);
    let t1 = t0 + 20 * MS;
    let mut pending = Pending::new();
    let stamp = Stamp::at(t1);
    pending.push(Input::Move { at: pt, stamp });
    pending.push(Input::Down {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp,
    });
    pending.push(Input::Up {
        button: Pointer::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp,
    });
    phases.dispatch(&mut pending, t1);
    {
        let lease = phases.lease();
        let fires = *lease.state(st).expect("state").minus_fires.get(&lease);
        assert_eq!(
            fires, 1,
            "blocked negative pad press must reach handler under RUBBER"
        );
    }

    // 1 Paint ON, 0 B/M/P -> records MUST change from State::Blocked!
    delta.reset();
    let v_on = step_frame(&mut phases, false, t1, &mut delta);
    assert_eq!(v_on.lane(BUILD), 0);
    assert_eq!(v_on.lane(MEASURE), 0);
    assert_eq!(v_on.lane(PLACE), 0);
    assert_eq!(v_on.lane(PAINT), 1);
    let minus_refused_quads = segment_quads(&delta, minus);
    assert_ne!(
        minus_refused_quads, minus_blocked_quads,
        "RUBBER State::Refused on blocked negative pad MUST change records under MotionMode::Off"
    );
    assert_eq!(phases.next_paint_wake(), Some(t1 + FLASH));

    // Mid-flash: 0 Paints.
    delta.reset();
    let v_mid = step_frame(&mut phases, false, t1 + 100 * MS, &mut delta);
    assert_eq!(v_mid.lane(PAINT), 0);

    // At `refused_at + flash`: 1 Paint OFF, 0 B/M/P -> returns to exact Blocked records!
    delta.reset();
    let v_off = step_frame(&mut phases, false, t1 + FLASH, &mut delta);
    assert_eq!(v_off.lane(BUILD), 0);
    assert_eq!(v_off.lane(MEASURE), 0);
    assert_eq!(v_off.lane(PLACE), 0);
    assert_eq!(v_off.lane(PAINT), 1);
    assert_eq!(segment_quads(&delta, minus), minus_blocked_quads);
    assert_eq!(phases.next_paint_wake(), None);
}

#[test]
fn rubber_plus_pad_refused_and_hold_fill_fits_reserve_and_leaves_seam_visible() {
    let (mut phases, st, plus, _minus) = setup_rubber();
    let mut delta = FrameDelta::with_capacity(CAP);
    let t2 = Instant::now();

    // Focused ADD pad under RUBBER with BOTH Refused + full-width Hold fill:
    // 0 over_reserve, 0 chunk_moves, square trailing corners [13, 0, 0, 13], seam visible!
    let mut tab = Pending::new();
    tab.push(Input::Key {
        key: Key::Named(NamedKey::Tab),
        code: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(t2),
    });
    tab.push(Input::Key {
        key: Key::Named(NamedKey::Tab),
        code: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(t2 + 2 * MS),
    });
    phases.dispatch(&mut tab, t2 + 2 * MS);
    assert_eq!(phases.focused(), Some(plus));

    let _ = phases.lease().update(st, |s, m| {
        s.plus_blocked.set(m, true);
        refuse(&mut s.plus_refused, m, FrameInstant::from_input(t2));
        s.holds
            .set(m, 0, Hold::active(FrameInstant::from_input(t2), 400));
    });
    delta.reset();
    let _ = step_frame(&mut phases, false, t2 + 400 * MS, &mut delta);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);

    let [_, _, bw, bh] = bounds_of(&phases, plus);
    let seam_w = kui::theme_rubber::RUBBER
        .recipe(dashboard::ACTION_PAD, Finish::Positive)
        .seam_w;
    assert_eq!(seam_w, 1.0);
    let plus_quads = segment_quads(&delta, plus);
    assert!(
        plus_quads
            .iter()
            .any(|q| q.rect == [bw - seam_w, 0.0, bw, bh] && q.radii_f32() == [0.0; 4]),
        "RUBBER ADD trailing seam must remain present"
    );
    let fill = plus_quads.last().expect("hold fill quad");
    assert_eq!(
        fill.rect,
        [0.0, 0.0, bw - seam_w, bh],
        "RUBBER ADD full-width hold fill must stop before 1 pt seam"
    );
    assert_eq!(
        fill.radii_f32(),
        [13.0, 0.0, 0.0, 13.0],
        "RUBBER ADD full-width hold fill keeps square trailing corners"
    );
}
