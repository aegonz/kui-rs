//! The value API's action forms and sources, through a lease alone.
//!
//! Every action form fits each seat (a control's change, its commit) and
//! infers there; [`To`] hands the new value, never the old; a reducer of a
//! [`Commit`] gets both ends. A source peeks what its cell holds, and
//! nothing once its state is gone, and the two older source traits read
//! as they did through their new blanket impls.

use kui_core::cells::{Latest, LatestTx, Local, Shared, SharedTx};
use kui_core::numeric::Fixed;
use std::sync::{Arc, Mutex};

use kui_core::layout::Size;
use kui_core::phase::{
    Action, ActionCx, Body, Config, Lease, LensAtMut, Marks, MeasureCx, Memo, PaintCx, Phases, Rd,
    StateId, lane,
};
use kui_records::FrameDelta;
use kui_widgets::{
    BoolSource, Change, Commit, MaskSource, OnChange, OnCommit, ReadSource, To, ValueSource,
};

kui_core::state! {
    struct Probe {
        flag: Local<bool>,
        mask: Local<u32>,
        level: Local<f32>,
        #[cells(flag_at)]
        flags: [Local<bool>; 2],
        runs: Local<u32>,
        message: Local<u32>,
        change: Local<Option<Change<bool>>>,
        commit: Local<Option<Commit<f32>>>,
        flag_to: Local<Option<bool>>,
        level_to: Local<Option<f32>>,
        /// A worker's count.
        count: Latest<u32>,
        /// A flag a worker shares.
        ready: Shared<bool>,
        /// Twice the level.
        twice: Memo<f32>,
    }
}

fn twice(rd: &Rd<'_, lane::Memo>, st: StateId<Probe>) -> f32 {
    2.0 * *rd.local(&rd.state(st).level)
}

/// The probe's state, and the senders of its worker cells.
struct Made {
    st: StateId<Probe>,
    _count: LatestTx<u32>,
    _ready: SharedTx<bool>,
}

fn make(lease: &mut Lease<'_>) -> Made {
    let (count, count_tx) = Latest::new(lease.changes(), 5);
    let (ready, ready_tx) = Shared::new(lease.changes(), true);
    let st = lease.insert_state(|cx| Probe {
        flag: cx.local(true),
        mask: cx.local(0b101),
        level: cx.local(0.25),
        flags: [cx.local(false), cx.local(true)],
        runs: cx.local(0),
        message: cx.local(0),
        change: cx.local(None),
        commit: cx.local(None),
        flag_to: cx.local(None),
        level_to: cx.local(None),
        count,
        ready,
        twice: cx.memo(twice),
    });
    Made {
        st,
        _count: count_tx,
        _ready: ready_tx,
    }
}

/// Element `at` of `flags`, to write (`#[inline(never)]`: one address).
#[inline(never)]
fn flag_get(probe: &Probe, at: u32) -> &Local<bool> {
    &probe.flags[at as usize]
}

#[inline(never)]
fn flag_get_mut(probe: &mut Probe, at: u32) -> &mut Local<bool> {
    &mut probe.flags[at as usize]
}

fn run(probe: &mut Probe, marks: &mut Marks) {
    probe.runs.edit(marks, |n| *n += 1);
}

fn note(probe: &mut Probe, marks: &mut Marks, message: u32) {
    let _ = probe.message.set(marks, message);
}

fn changed(cx: &mut ActionCx<'_>, st: StateId<Probe>, (): (), change: Change<bool>) {
    let _ = cx.update(st, |probe, marks| probe.change.set(marks, Some(change)));
}

fn committed(cx: &mut ActionCx<'_>, st: StateId<Probe>, (): (), commit: Commit<f32>) {
    let _ = cx.update(st, |probe, marks| probe.commit.set(marks, Some(commit)));
}

fn set_flag(cx: &mut ActionCx<'_>, st: StateId<Probe>, (): (), to: bool) {
    let _ = cx.update(st, |probe, marks| probe.flag_to.set(marks, Some(to)));
}

fn set_level(cx: &mut ActionCx<'_>, st: StateId<Probe>, (): (), to: f32) {
    let _ = cx.update(st, |probe, marks| probe.level_to.set(marks, Some(to)));
}

/// A control's change seat, as a checkbox's `.then` is.
fn on_change<C: OnChange<bool>>(on: C) -> C {
    on
}

/// A control's commit seat, as a slider's `on_commit` will be.
fn on_commit<C: OnCommit<f32>>(on: C) -> C {
    on
}

fn read<T: Copy>(lease: &Lease<'_>, st: StateId<Probe>, cell: fn(&Probe) -> &Local<T>) -> T {
    *cell(lease.state(st).expect("the probe's state")).get(lease)
}

/// `Action::on`, `Action::with` and `Action::new` fit the change seat and
/// the commit seat, alone, in an `Option` and in a pair, with no type
/// written; the full form's reducer gets the change or both ends of the
/// commit.
#[test]
fn every_action_form_fits_each_seat() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let st = make(&mut lease).st;
    let change = Change {
        from: false,
        to: true,
    };
    on_change(Action::on(st, run)).change(&mut lease, change);
    on_change(Action::with(st, 7, note)).change(&mut lease, change);
    let message = read(&lease, st, |p| &p.message);
    assert_eq!(message, 7, "`with` got its message");
    on_change(Action::new(st, (), changed)).change(&mut lease, change);
    on_change(Some(Action::on(st, run))).change(&mut lease, change);
    let none = None::<To<Action<Probe, (), bool>>>;
    on_change((Action::on(st, run), (Action::with(st, 11, note), none))).change(&mut lease, change);
    assert_eq!(read(&lease, st, |p| &p.runs), 3, "three `on` runs");
    assert_eq!(read(&lease, st, |p| &p.message), 11, "both of a pair");
    assert_eq!(read(&lease, st, |p| &p.change), Some(change), "the change");

    let commit = Commit {
        from: 0.25,
        to: 0.5,
    };
    on_commit(Action::on(st, run)).commit(&mut lease, commit);
    on_commit(Action::with(st, 9, note)).commit(&mut lease, commit);
    assert_eq!(read(&lease, st, |p| &p.message), 9);
    on_commit(Action::new(st, (), committed)).commit(&mut lease, commit);
    on_commit((Some(Action::on(st, run)), (Action::with(st, 13, note), ())))
        .commit(&mut lease, commit);
    assert_eq!(read(&lease, st, |p| &p.runs), 5, "two more `on` runs");
    assert_eq!(read(&lease, st, |p| &p.message), 13, "both of a pair");
    assert_eq!(read(&lease, st, |p| &p.commit), Some(commit), "both ends");
}

/// `To` fires an action with the new value alone, in either seat, never
/// the old one; over `Action::on` it infers the value's type too.
#[test]
fn to_hands_the_new_value_alone() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let st = make(&mut lease).st;
    let change = Change {
        from: true,
        to: false,
    };
    on_change(To(Action::new(st, (), set_flag))).change(&mut lease, change);
    assert_eq!(
        read(&lease, st, |p| &p.flag_to),
        Some(false),
        "the new value"
    );
    on_commit(To(Action::new(st, (), set_level))).commit(
        &mut lease,
        Commit {
            from: 0.25,
            to: 0.75,
        },
    );
    assert_eq!(read(&lease, st, |p| &p.level_to), Some(0.75), "the new end");
    on_change(To(Action::on(st, run))).change(&mut lease, change);
    on_commit(To(Action::on(st, run))).commit(&mut lease, Commit { from: 0.0, to: 1.0 });
    assert_eq!(read(&lease, st, |p| &p.runs), 2);
}

/// Each source peeks what it holds: `()` is `false` or an empty mask, a
/// constant itself, and a lens its cell: a whole field over a `Local`, a
/// `Latest` or a `Shared`, an element and an element to write over a
/// `Local`. Once the state is gone a lens peeks nothing, and the older
/// traits fall back as they did: `false`, an empty mask.
#[test]
fn sources_peek_their_cells_and_nothing_once_gone() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let made = make(&mut lease);
    let st = made.st;
    assert_eq!(ValueSource::<bool>::peek_value((), &lease), Some(false));
    assert_eq!(ValueSource::<u32>::peek_value((), &lease), Some(0));
    assert_eq!(true.peek_value(&lease), Some(true));
    assert_eq!(3_u8.peek_value(&lease), Some(3));
    assert_eq!(7_u32.peek_value(&lease), Some(7));
    assert_eq!((-2_i32).peek_value(&lease), Some(-2));
    assert_eq!(0.5_f32.peek_value(&lease), Some(0.5));
    assert_eq!(Fixed::ZERO.peek_value(&lease), Some(Fixed::ZERO));

    let flag = Probe::flag(st);
    let mask = Probe::mask(st);
    let level = Probe::level(st);
    let second = Probe::flag_at(st, 1);
    let first_mut = LensAtMut::new(st, flag_get, flag_get_mut, 0);
    let count = Probe::count(st);
    let ready = Probe::ready(st);
    assert_eq!(count.peek_value(&lease), Some(5), "a `Latest`");
    assert_eq!(ready.peek_value(&lease), Some(true), "a `Shared`");
    assert_eq!(flag.peek_value(&lease), Some(true));
    assert_eq!(mask.peek_value(&lease), Some(0b101));
    assert_eq!(level.peek_value(&lease), Some(0.25));
    assert_eq!(second.peek_value(&lease), Some(true));
    assert_eq!(first_mut.peek_value(&lease), Some(false));
    assert!(flag.peek_bool(&lease) && !first_mut.peek_bool(&lease));
    assert_eq!(mask.peek_mask(&lease), 0b101);

    assert!(lease.remove_state(st));
    assert_eq!(flag.peek_value(&lease), None, "gone: nothing");
    assert_eq!(mask.peek_value(&lease), None);
    assert_eq!(level.peek_value(&lease), None);
    assert_eq!(second.peek_value(&lease), None);
    assert_eq!(first_mut.peek_value(&lease), None);
    assert_eq!(count.peek_value(&lease), None);
    assert_eq!(ready.peek_value(&lease), None);
    assert!(!flag.peek_bool(&lease), "the old fallback: false");
    assert_eq!(mask.peek_mask(&lease), 0, "the old fallback: all clear");
}

/// What a root read through each source in Paint.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Painted {
    unit_bool: bool,
    unit_mask: u32,
    constant: f32,
    flag: bool,
    second: bool,
    first_mut: bool,
    count: u32,
    ready: bool,
    twice: f32,
    old_bool: bool,
    old_mask: u32,
}

/// A root whose Paint reads every kind of source and keeps what it read.
struct PaintProbe {
    st: StateId<Probe>,
    painted: Arc<Mutex<Option<Painted>>>,
}

impl Body for PaintProbe {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(10.0, 10.0)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        let st = self.st;
        let painted = Painted {
            unit_bool: ReadSource::<bool>::read_value((), rd),
            unit_mask: ReadSource::<u32>::read_value((), rd),
            constant: 0.5_f32.read_value(rd),
            flag: Probe::flag(st).read_value(rd),
            second: Probe::flag_at(st, 1).read_value(rd),
            first_mut: LensAtMut::new(st, flag_get, flag_get_mut, 0).read_value(rd),
            count: Probe::count(st).read_value(rd),
            ready: Probe::ready(st).read_value(rd),
            twice: rd.state(st).twice.read_value(rd),
            old_bool: Probe::flag(st).read_bool(rd),
            old_mask: Probe::mask(st).read_mask(rd),
        };
        *self.painted.lock().expect("the probe's lock") = Some(painted);
    }
}

/// Each source reads in Paint what it peeks in a handler: `()`, a
/// constant, a lens on a `Local`, `Latest` or `Shared`, an element (to
/// read and to write) and a memo; the older traits read as they did.
#[test]
fn sources_read_their_cells_in_paint() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(100, 100, 1.0);
    let made = make(&mut unrooted.lease());
    let painted = Arc::new(Mutex::new(None));
    let mut phases = unrooted.root(PaintProbe {
        st: made.st,
        painted: Arc::clone(&painted),
    });
    phases.frame(false, &mut FrameDelta::new());
    let read = *painted.lock().expect("the probe's lock");
    assert_eq!(
        read,
        Some(Painted {
            unit_bool: false,
            unit_mask: 0,
            constant: 0.5,
            flag: true,
            second: true,
            first_mut: false,
            count: 5,
            ready: true,
            twice: 0.5,
            old_bool: true,
            old_mask: 0b101,
        })
    );
}
