//! Node deadlines (1.3 P0, extracted from MT-25's): `EventCx::arm_deadline`,
//! `Lease::arm_deadline`, `Event::Deadline`, the 8-entry table, its order
//! among the input, unmount clearing and the covered epoch.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{Body, Config, EventCx, Phases};
use crate::input::{Event, Handled, Input, Key, KeyCode, Modifiers, Pass, Pending, Stamp};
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
    assert!(taken(&log).is_empty(), "the replaced time does not fire");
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
        ["n:deadline@100 epoch 0", "n:key@200", "n:up@210"]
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
    key(&mut pending, true, t0 + 200 * MS);
    phases.dispatch(&mut pending, t0 + 200 * MS);
    assert!(taken(&log).is_empty(), "it never fires");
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
    phases.dispatch(&mut pending, t0 + 100 * MS);
    assert_eq!(taken(&log).len(), super::dispatch::FIRES_A_CALL);
}

/// The covered epoch counts each cover of a shown window, and a deadline
/// that passed while covered fires at the next dispatch, seeing it.
#[test]
fn the_covered_epoch_counts_covers() {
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
    assert_eq!(phases.covered_epoch(), 1, "showing is no cover");
    assert_eq!(phases.lease().covered_epoch(), 1);

    assert!(phases.lease().arm_deadline(node, Some(t0 + 100 * MS)));
    phases.set_occluded(true);
    phases.set_occluded(false);
    let mut pending = Pending::new();
    phases.dispatch(&mut pending, t0 + 5000 * MS);
    assert_eq!(
        taken(&log),
        ["n:deadline@100 epoch 2"],
        "fires once, late, and its handler sees the cover"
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
        ["n:deadline@100 epoch 0", "n:key@200"],
        "the key went to the focus the deadline took"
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
/// arming: an input before the deadline brings it early, which the
/// unplanted window never does.
#[test]
#[cfg(feature = "mutants")]
fn a_deadline_fired_at_now_is_caught() {
    let answer = |plant: bool| {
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
        key(&mut pending, true, t0 + 100 * MS);
        phases.dispatch(&mut pending, t0 + 100 * MS);
        taken(&log)
    };
    assert_eq!(answer(false), ["n:key@100"], "unplanted: on time");
    assert_ne!(answer(true), answer(false), "planted: caught");
}
