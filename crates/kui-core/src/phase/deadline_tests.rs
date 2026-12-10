//! Node deadlines: `EventCx::arm_deadline`, `Lease::arm_deadline`,
//! `Event::Deadline`, the 8-entry table, its order among the input and
//! with the long press, unmount clearing, the bound on one call's fires,
//! the covered window and its epoch.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::dispatch_tests::{As, PLAIN, TAKES, Win};
use super::{Body, Config, EventCx, Phases};
use crate::input::{
    Button, Event, Handled, Input, Key, KeyCode, Modifiers, Pass, Pending, Point, Stamp,
};
use crate::node::{MountSpec, NodeFlags, NodeId, NodeKind};
use crate::slots::At;

const MS: Duration = Duration::from_millis(1);
type Log = Arc<Mutex<Vec<String>>>;

/// A node that logs its keys and deadlines, by milliseconds from `t0`.
struct Timer {
    name: &'static str,
    t0: Instant,
    log: Log,
    /// Arm this long after a key press's stamp.
    hold: Option<Duration>,
    /// Cancel the deadline at the key's release.
    cancel_on_release: bool,
    /// Re-arm this long after each deadline's instant (zero: the same
    /// instant, already past).
    rearm: Option<Duration>,
    /// Take the focus from the deadline's handler.
    focus_on_deadline: bool,
    /// Cancel this node's deadline from the deadline's handler.
    cancels: Option<NodeId>,
    /// Unmount this node from the deadline's handler.
    unmounts: Option<NodeId>,
}

impl Timer {
    fn new(name: &'static str, t0: Instant, log: &Log) -> Self {
        Self {
            name,
            t0,
            log: Arc::clone(log),
            hold: None,
            cancel_on_release: false,
            rearm: None,
            focus_on_deadline: false,
            cancels: None,
            unmounts: None,
        }
    }

    fn ms(&self, at: Instant) -> u128 {
        at.duration_since(self.t0).as_millis()
    }
}

impl Body for Timer {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match *event {
            Event::Key { pressed: true, .. } => {
                let at = cx.stamp().os;
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("{}:key@{}", self.name, self.ms(at)));
                if let Some(hold) = self.hold {
                    assert!(cx.arm_deadline(Some(at + hold)), "the table has room");
                }
                Handled::Yes
            }
            Event::Key { pressed: false, .. } => {
                let at = cx.stamp().os;
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("{}:up@{}", self.name, self.ms(at)));
                if self.cancel_on_release {
                    assert!(cx.arm_deadline(None), "a cancel is never refused");
                }
                Handled::Yes
            }
            Event::Deadline { at } => {
                assert_eq!(cx.pass(), Pass::Direct, "a deadline goes to its node alone");
                assert_eq!(cx.stamp().os, at, "stamped at its own instant");
                self.log.lock().unwrap().push(format!(
                    "{}:deadline@{} epoch {}",
                    self.name,
                    self.ms(at),
                    cx.covered_epoch()
                ));
                if let Some(after) = self.rearm {
                    assert!(cx.arm_deadline(Some(at + after)));
                }
                if self.focus_on_deadline {
                    cx.focus();
                }
                if let Some(other) = self.cancels {
                    assert!(cx.lease().arm_deadline(other, None));
                }
                if let Some(other) = self.unmounts {
                    cx.lease().unmount(other).expect("unmounts");
                }
                Handled::Yes
            }
            Event::FocusGained { by, .. } => {
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("{}:focus {by:?}", self.name));
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

/// The window's root: no input of its own.
struct Root;

impl Body for Root {}

fn window() -> Phases {
    Phases::new(Config::default(), || {}, Root)
}

fn spec() -> MountSpec {
    MountSpec {
        flags: NodeFlags::KEYS | NodeFlags::FOCUSABLE,
        ..MountSpec::new(NodeKind::new(11))
    }
}

fn mount(phases: &mut Phases, body: Timer) -> NodeId {
    let root = phases.root();
    phases
        .lease()
        .mount(Some(root), At::End, spec(), body)
        .expect("mounts")
}

fn key(pending: &mut Pending, pressed: bool, os: Instant) {
    pending.push(Input::Key {
        key: Key::Character('x'),
        code: Some(KeyCode::KEY_X),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: crate::input::Text::EMPTY,
        command: None,
        stamp: Stamp::at(os),
    });
}

fn taken(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.lock().unwrap())
}

/// Eight deadlines fire once each, in time order, to their own nodes; a
/// ninth arm is refused and counted; an unmounted node's never fires.
#[test]
fn deadlines_fire_once_in_time_order_and_a_ninth_is_refused() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let names = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
    let nodes: Vec<NodeId> = names
        .iter()
        .map(|&name| mount(&mut phases, Timer::new(name, t0, &log)))
        .collect();
    let offsets = [400, 100, 300, 200, 150, 250, 350, 450];
    for (&node, &ms) in nodes.iter().zip(&offsets) {
        assert!(phases.lease().arm_deadline(node, Some(t0 + ms * MS)));
    }
    assert!(
        !phases.lease().arm_deadline(nodes[8], Some(t0 + 50 * MS)),
        "a ninth is refused"
    );
    assert_eq!(phases.deadlines_full(), 1, "and counted");
    assert!(
        phases.lease().arm_deadline(nodes[1], Some(t0 + 100 * MS)),
        "a node that holds one replaces it in a full table"
    );
    assert_eq!(phases.deadlines_full(), 1, "not a refusal");
    assert!(phases.armed());
    phases.lease().unmount(nodes[2]).expect("unmounts");
    assert_eq!(phases.next_deadline(), Some(t0 + 100 * MS));

    let mut pending = Pending::new();
    phases.dispatch(&mut pending, t0 + 99 * MS);
    assert!(taken(&log).is_empty(), "nothing is due before its instant");
    phases.dispatch(&mut pending, t0 + 1000 * MS);
    assert_eq!(
        taken(&log),
        [
            "b:deadline@100 epoch 0",
            "e:deadline@150 epoch 0",
            "d:deadline@200 epoch 0",
            "f:deadline@250 epoch 0",
            "g:deadline@350 epoch 0",
            "a:deadline@400 epoch 0",
            "h:deadline@450 epoch 0",
        ],
        "in time order, once each, the unmounted node's never"
    );
    assert_eq!(phases.next_deadline(), None);
    assert!(!phases.armed(), "nothing left to arm the input");
    phases.dispatch(&mut pending, t0 + 2000 * MS);
    assert!(taken(&log).is_empty(), "each fired once");
    assert!(
        phases.lease().arm_deadline(nodes[8], Some(t0 + 2100 * MS)),
        "room again"
    );
}

/// A new ask replaces the node's earlier one, and `None` cancels it.
#[test]
fn a_new_ask_replaces_the_old_and_none_cancels() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let node = mount(&mut phases, Timer::new("n", t0, &log));
    phases.lease().focus(Some(node));
    let mut pending = Pending::new();
    assert!(phases.lease().arm_deadline(node, Some(t0 + 100 * MS)));
    assert!(phases.lease().arm_deadline(node, Some(t0 + 200 * MS)));
    assert_eq!(phases.next_deadline(), Some(t0 + 200 * MS), "replaced");
    phases.dispatch(&mut pending, t0 + 150 * MS);
    assert_eq!(
        taken(&log),
        ["n:focus Program"],
        "the replaced time does not fire"
    );
    phases.dispatch(&mut pending, t0 + 250 * MS);
    assert_eq!(taken(&log), ["n:deadline@200 epoch 0"]);

    assert!(phases.lease().arm_deadline(node, Some(t0 + 300 * MS)));
    assert!(phases.lease().arm_deadline(node, None));
    assert_eq!(
        phases.next_deadline(),
        None,
        "cancelled: nothing to wake for"
    );
    key(&mut pending, true, t0 + 400 * MS);
    phases.dispatch(&mut pending, t0 + 400 * MS);
    assert_eq!(taken(&log), ["n:key@400"], "no deadline at the old time");
    assert!(!phases.armed());
    assert!(phases.lease().arm_deadline(node, None), "a cancel of none");
}

/// A deadline fires in time order among the input: before an input stamped
/// after it, after one stamped before it; and a release stamped before a
/// hold's deadline cancels it even when dispatched after the deadline.
#[test]
fn a_deadline_fires_in_order_among_the_input() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let node = mount(&mut phases, Timer::new("n", t0, &log));
    phases.lease().focus(Some(node));
    let mut pending = Pending::new();

    assert!(phases.lease().arm_deadline(node, Some(t0 + 100 * MS)));
    key(&mut pending, true, t0 + 200 * MS);
    key(&mut pending, false, t0 + 210 * MS);
    phases.dispatch(&mut pending, t0 + 300 * MS);
    assert_eq!(
        taken(&log),
        [
            "n:focus Program",
            "n:deadline@100 epoch 0",
            "n:key@200",
            "n:up@210"
        ]
    );

    assert!(phases.lease().arm_deadline(node, Some(t0 + 400 * MS)));
    key(&mut pending, true, t0 + 350 * MS);
    key(&mut pending, false, t0 + 360 * MS);
    phases.dispatch(&mut pending, t0 + 500 * MS);
    assert_eq!(
        taken(&log),
        ["n:key@350", "n:up@360", "n:deadline@400 epoch 0"]
    );

    phases.lease().body_mut::<Timer>(node).unwrap().hold = Some(600 * MS);
    phases
        .lease()
        .body_mut::<Timer>(node)
        .unwrap()
        .cancel_on_release = true;
    key(&mut pending, true, t0 + 1000 * MS);
    phases.dispatch(&mut pending, t0 + 1000 * MS);
    assert_eq!(phases.next_deadline(), Some(t0 + 1600 * MS));
    key(&mut pending, false, t0 + 1300 * MS);
    phases.dispatch(&mut pending, t0 + 1700 * MS);
    assert_eq!(
        taken(&log),
        ["n:key@1000", "n:up@1300"],
        "the release came first, so the hold never fired"
    );
    assert_eq!(phases.next_deadline(), None);
}

/// An unmounted node's deadline wakes nothing and never fires; a full
/// table frees its slot before refusing an arm.
#[test]
fn an_unmounted_nodes_deadline_is_cleared() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let lone = mount(&mut phases, Timer::new("lone", t0, &log));
    assert!(phases.lease().arm_deadline(lone, Some(t0 + 100 * MS)));
    phases.lease().unmount(lone).expect("unmounts");
    assert_eq!(
        phases.next_deadline(),
        None,
        "no wake for an unmounted node"
    );
    let mut pending = Pending::new();
    phases.dispatch(&mut pending, t0 + 200 * MS);
    assert!(taken(&log).is_empty(), "it never fires");
    assert!(!phases.armed(), "freed at a dispatch with no input too");
    assert!(phases.lease().arm_deadline(lone, None));
    let other = mount(&mut phases, Timer::new("other", t0, &log));
    assert!(phases.lease().arm_deadline(other, Some(t0 + 250 * MS)));
    phases.lease().unmount(other).expect("unmounts");
    key(&mut pending, true, t0 + 300 * MS);
    phases.dispatch(&mut pending, t0 + 300 * MS);
    assert!(taken(&log).is_empty(), "nor with input");
    assert!(!phases.armed(), "freed at the dispatch's end");

    let nodes: Vec<NodeId> = (0..9)
        .map(|_| mount(&mut phases, Timer::new("n", t0, &log)))
        .collect();
    for &node in &nodes[..8] {
        assert!(phases.lease().arm_deadline(node, Some(t0 + 300 * MS)));
    }
    phases.lease().unmount(nodes[3]).expect("unmounts");
    assert!(
        phases.lease().arm_deadline(nodes[8], Some(t0 + 300 * MS)),
        "the unmounted node's slot is freed for a ninth"
    );
    assert_eq!(phases.deadlines_full(), 0);
    assert!(
        !phases.lease().arm_deadline(lone, Some(t0 + 300 * MS)),
        "an unmounted node arms nothing"
    );
    assert!(
        phases.lease().arm_deadline(lone, None),
        "nor is its cancel refused"
    );
    phases.dispatch(&mut pending, t0 + 300 * MS);
    assert_eq!(taken(&log).len(), 8, "the eight mounted nodes' deadlines");
}

/// A handler may re-arm from its deadline: a later time waits for its
/// dispatch, and one due by this dispatch's clock fires in it, in order.
#[test]
fn a_handler_rearms_from_its_deadline() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let mut timer = Timer::new("n", t0, &log);
    timer.rearm = Some(100 * MS);
    let node = mount(&mut phases, timer);
    let mut pending = Pending::new();
    assert!(phases.lease().arm_deadline(node, Some(t0 + 100 * MS)));
    phases.dispatch(&mut pending, t0 + 100 * MS);
    assert_eq!(taken(&log), ["n:deadline@100 epoch 0"]);
    assert_eq!(phases.next_deadline(), Some(t0 + 200 * MS));
    phases.dispatch(&mut pending, t0 + 350 * MS);
    assert_eq!(
        taken(&log),
        ["n:deadline@200 epoch 0", "n:deadline@300 epoch 0"]
    );
    assert_eq!(phases.next_deadline(), Some(t0 + 400 * MS));
}

/// Deadlines due at one instant fire in the order their nodes took their
/// slots, not their mount order: a replace keeps its node's slot, and a
/// cancel or an unmount closes the gap without reordering the rest.
#[test]
fn deadlines_at_one_instant_fire_in_slot_order() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let nodes: Vec<NodeId> = ["a", "b", "c", "d", "e", "f"]
        .iter()
        .map(|&name| mount(&mut phases, Timer::new(name, t0, &log)))
        .collect();
    let at = t0 + 100 * MS;
    // Slots: c a f e b d.
    for i in [2, 0, 5, 4, 1, 3] {
        assert!(phases.lease().arm_deadline(nodes[i], Some(at)));
    }
    assert!(
        phases.lease().arm_deadline(nodes[0], Some(at)),
        "a replaces its own, in its slot"
    );
    assert!(phases.lease().arm_deadline(nodes[5], None), "f cancels");
    phases.lease().unmount(nodes[4]).expect("e unmounts");
    let mut pending = Pending::new();
    phases.dispatch(&mut pending, t0 + 50 * MS);
    assert!(taken(&log).is_empty(), "none due");
    phases.dispatch(&mut pending, at);
    assert_eq!(
        taken(&log),
        [
            "c:deadline@100 epoch 0",
            "a:deadline@100 epoch 0",
            "b:deadline@100 epoch 0",
            "d:deadline@100 epoch 0",
        ]
    );
}

/// A re-arm from the firing handler takes a new slot, behind a peer due
/// at the same instant: the peer fires second, not after the re-armer's
/// whole run.
#[test]
fn a_rearm_from_its_handler_goes_behind_its_peers() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let mut first = Timer::new("x", t0, &log);
    first.rearm = Some(Duration::ZERO);
    let first = mount(&mut phases, first);
    let peer = mount(&mut phases, Timer::new("y", t0, &log));
    let at = t0 + 100 * MS;
    assert!(phases.lease().arm_deadline(first, Some(at)));
    assert!(phases.lease().arm_deadline(peer, Some(at)));
    let mut pending = Pending::new();
    phases.dispatch(&mut pending, at);
    let log = taken(&log);
    assert_eq!(log.len(), super::dispatch::FIRES_A_CALL);
    assert_eq!(
        log[..3],
        [
            "x:deadline@100 epoch 0",
            "y:deadline@100 epoch 0",
            "x:deadline@100 epoch 0",
        ]
    );
}

/// A node that keeps re-arming in the past cannot hold the thread: one
/// call fires at most nine, and the next dispatch fires the rest.
#[test]
fn a_node_rearming_in_the_past_is_bounded() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let mut timer = Timer::new("n", t0, &log);
    timer.rearm = Some(Duration::ZERO);
    let node = mount(&mut phases, timer);
    let mut pending = Pending::new();
    assert!(phases.lease().arm_deadline(node, Some(t0 + 100 * MS)));
    phases.dispatch(&mut pending, t0 + 100 * MS);
    assert_eq!(taken(&log).len(), super::dispatch::FIRES_A_CALL);
    assert_eq!(phases.next_deadline(), Some(t0 + 100 * MS), "still due");
    assert_eq!(phases.deadline_fires_capped(), 1, "counted");
    phases.dispatch(&mut pending, t0 + 100 * MS);
    assert_eq!(taken(&log).len(), super::dispatch::FIRES_A_CALL);
    assert_eq!(phases.deadline_fires_capped(), 2);
    phases.lease().body_mut::<Timer>(node).unwrap().rearm = None;
    phases.dispatch(&mut pending, t0 + 100 * MS);
    assert_eq!(taken(&log).len(), 1, "its last fire");
    assert_eq!(phases.deadline_fires_capped(), 2, "under the bound");
}

/// The bound holds before each input as at the dispatch's end: a node
/// re-arming in the past fires nine, then the input comes, then nine more,
/// and each call that stops at the bound counts once. (A per-input call
/// that loops until none is due hangs here instead of failing: the bound
/// is gone.)
#[test]
fn a_node_rearming_in_the_past_yields_to_each_input() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let mut timer = Timer::new("n", t0, &log);
    timer.rearm = Some(Duration::ZERO);
    let node = mount(&mut phases, timer);
    phases.lease().focus(Some(node));
    let mut pending = Pending::new();
    phases.dispatch(&mut pending, t0 + 50 * MS);
    assert_eq!(taken(&log), ["n:focus Program"]);
    assert!(phases.lease().arm_deadline(node, Some(t0 + 100 * MS)));
    key(&mut pending, true, t0 + 200 * MS);
    key(&mut pending, false, t0 + 210 * MS);
    phases.dispatch(&mut pending, t0 + 300 * MS);
    let nine = || {
        std::iter::repeat_n(
            "n:deadline@100 epoch 0".to_owned(),
            super::dispatch::FIRES_A_CALL,
        )
    };
    let expected: Vec<String> = nine()
        .chain(["n:key@200".to_owned()])
        .chain(nine())
        .chain(["n:up@210".to_owned()])
        .chain(nine())
        .collect();
    assert_eq!(
        taken(&log),
        expected,
        "nine, the key, nine, its release, nine"
    );
    assert_eq!(
        phases.deadline_fires_capped(),
        3,
        "one a call: before each input and at the end"
    );
    assert_eq!(phases.next_deadline(), Some(t0 + 100 * MS), "still due");
}

/// The covered epoch counts each cover of a shown window and each show of
/// a covered one, and a deadline that passed while covered fires at the
/// next dispatch, seeing it.
#[test]
fn the_covered_epoch_counts_covers_and_shows() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let node = mount(&mut phases, Timer::new("n", t0, &log));
    assert_eq!(phases.covered_epoch(), 0);
    phases.set_occluded(true);
    assert_eq!(phases.covered_epoch(), 1);
    phases.set_occluded(true);
    assert_eq!(phases.covered_epoch(), 1, "already covered");
    phases.set_occluded(false);
    assert_eq!(phases.covered_epoch(), 2, "the show counts too");
    assert_eq!(phases.lease().covered_epoch(), 2);

    phases.lease().focus(Some(node));
    assert!(phases.lease().arm_deadline(node, Some(t0 + 100 * MS)));
    phases.set_occluded(true);
    let mut pending = Pending::new();
    phases.dispatch(&mut pending, t0 + 200 * MS);
    key(&mut pending, true, t0 + 300 * MS);
    key(&mut pending, false, t0 + 310 * MS);
    phases.dispatch(&mut pending, t0 + 400 * MS);
    assert_eq!(
        taken(&log),
        ["n:focus Program", "n:key@300", "n:up@310"],
        "covered: input is dispatched, no deadline fires"
    );
    assert_eq!(phases.next_deadline(), Some(t0 + 100 * MS), "still held");
    phases.set_occluded(false);
    phases.dispatch(&mut pending, t0 + 5000 * MS);
    assert_eq!(
        taken(&log),
        ["n:deadline@100 epoch 4"],
        "fires once, late, at the first dispatch shown, and sees the cover"
    );
}

/// A deadline armed while the window is already covered (by an app
/// event's handler, or the cover's own cancel) sees the cover too: the
/// show moves the epoch past the value its arm read.
#[test]
fn a_deadline_armed_while_covered_sees_the_cover() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let node = mount(&mut phases, Timer::new("n", t0, &log));
    phases.set_occluded(true);
    assert_eq!(phases.lease().covered_epoch(), 1, "the value the arm reads");
    assert!(phases.lease().arm_deadline(node, Some(t0 + 100 * MS)));
    let mut pending = Pending::new();
    phases.dispatch(&mut pending, t0 + 200 * MS);
    assert!(taken(&log).is_empty(), "covered: it waits");
    phases.set_occluded(false);
    phases.dispatch(&mut pending, t0 + 300 * MS);
    assert_eq!(
        taken(&log),
        ["n:deadline@100 epoch 2"],
        "it fires once shown, and its handler reads another value"
    );
}

/// The focus a deadline's handler asks moves before the next input, with
/// the program's cause.
#[test]
fn a_deadlines_handler_takes_the_focus() {
    let t0 = Instant::now();
    let log = Log::default();
    let mut phases = window();
    let mut timer = Timer::new("n", t0, &log);
    timer.focus_on_deadline = true;
    let node = mount(&mut phases, timer);
    assert_eq!(phases.focused(), None);
    assert!(phases.lease().arm_deadline(node, Some(t0 + 100 * MS)));
    let mut pending = Pending::new();
    key(&mut pending, true, t0 + 200 * MS);
    phases.dispatch(&mut pending, t0 + 200 * MS);
    assert_eq!(phases.focused(), Some(node));
    assert_eq!(
        taken(&log),
        ["n:deadline@100 epoch 0", "n:focus Program", "n:key@200"],
        "the focus moved at the deadline, the program's, and the key went to it"
    );
}

/// An idle window holds nothing: unarmed, no deadline, and a dispatch
/// with no input returns at once.
#[test]
fn an_idle_window_is_unarmed() {
    let t0 = Instant::now();
    let mut phases = window();
    assert!(!phases.armed());
    assert_eq!(phases.next_deadline(), None);
    let mut pending = Pending::new();
    phases.dispatch(&mut pending, t0 + 1000 * MS);
    assert!(!phases.armed());
    assert_eq!(phases.deadlines_full(), 0);
}

/// `DeadlineFiresAtNow` fires a deadline at the first dispatch after its
/// arming, with input or without: the unplanted window waits for its
/// instant both times.
#[test]
#[cfg(feature = "mutants")]
fn a_deadline_fired_at_now_is_caught() {
    let answer = |plant: bool, input: bool| {
        let t0 = Instant::now();
        let log = Log::default();
        let mut phases = window();
        if plant {
            phases.plant_popup(super::PopupMutant::DeadlineFiresAtNow);
        }
        let node = mount(&mut phases, Timer::new("n", t0, &log));
        phases.lease().focus(Some(node));
        assert!(phases.lease().arm_deadline(node, Some(t0 + 300 * MS)));
        let mut pending = Pending::new();
        if input {
            key(&mut pending, true, t0 + 100 * MS);
        }
        phases.dispatch(&mut pending, t0 + 100 * MS);
        taken(&log)
    };
    assert_eq!(answer(false, false), ["n:focus Program"]);
    assert_eq!(answer(false, true), ["n:focus Program", "n:key@100"]);
    assert_eq!(
        answer(true, false),
        ["n:focus Program", "n:deadline@300 epoch 0"],
        "planted, no input: caught"
    );
    assert_eq!(
        answer(true, true),
        ["n:focus Program", "n:deadline@300 epoch 0", "n:key@100"],
        "planted, an input: caught"
    );
}

/// A long press and a node's deadline in one call fire in time order;
/// on a tie the long press first. Each goes its own way: the long press
/// up the `POINTER` chain, the deadline to its node alone.
#[test]
fn a_long_press_and_a_deadline_fire_in_time_order() {
    let mut w = Win::new();
    let base = w.now;
    let root = w.root();
    let gestures = As {
        flags: NodeFlags::POINTER | NodeFlags::GESTURES,
        ..PLAIN
    };
    let card = w.add(root, "card", [0.0, 0.0, 500.0, 500.0], gestures);
    let item = w.add(card, "item", [100.0, 100.0, 100.0, 50.0], TAKES);
    let other = w.add(root, "other", [600.0, 0.0, 10.0, 10.0], PLAIN);
    w.frame();
    let down = Input::Down {
        button: Button::Primary,
        at: Point::new(110.0, 110.0),
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(base),
    };
    let log = w.send(&[down]);
    assert_eq!(
        Win::only(&log, "down"),
        ["item down 10 10", "card down 110 110"]
    );
    assert_eq!(w.phases.next_deadline(), Some(base + 500 * MS));
    assert!(w.phases.lease().arm_deadline(item, Some(base + 500 * MS)));
    assert!(w.phases.lease().arm_deadline(other, Some(base + 400 * MS)));
    assert!(w.phases.lease().arm_deadline(card, Some(base + 600 * MS)));
    w.now = base + 700 * MS;
    assert_eq!(
        w.send(&[]),
        [
            "other deadline",
            "item long 10 10",
            "card long 110 110",
            "item deadline",
            "card deadline",
        ]
    );
    assert_eq!(w.phases.next_deadline(), None);
}

/// A deadline's handler that cancels another node's due deadline, or
/// unmounts that node, keeps it from firing in the same call.
#[test]
fn a_handler_cancels_or_unmounts_another_due_deadline() {
    for unmount in [false, true] {
        let t0 = Instant::now();
        let log = Log::default();
        let mut phases = window();
        let later = mount(&mut phases, Timer::new("later", t0, &log));
        let mut first = Timer::new("first", t0, &log);
        if unmount {
            first.unmounts = Some(later);
        } else {
            first.cancels = Some(later);
        }
        let first = mount(&mut phases, first);
        assert!(phases.lease().arm_deadline(first, Some(t0 + 100 * MS)));
        assert!(phases.lease().arm_deadline(later, Some(t0 + 200 * MS)));
        let mut pending = Pending::new();
        phases.dispatch(&mut pending, t0 + 300 * MS);
        assert_eq!(
            taken(&log),
            ["first:deadline@100 epoch 0"],
            "unmount {unmount}"
        );
        assert_eq!(phases.next_deadline(), None);
        assert!(!phases.armed(), "nothing held");
    }
}
