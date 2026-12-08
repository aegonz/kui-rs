//! MT-2 (MT-D1 §6, tests 1-8, 12, 13 and 15's frame path): the link's
//! supervisor on a scripted transport ([`Wire`]), its protocol pushing
//! into one window inbox, on a paused-time current-thread runtime that
//! runs the link on the test's thread. Every phase through real I/O
//! shapes, the requests, break-before-make, the probe, a full and a
//! closed sink, `NewGen`, the pending FIFO, fairness and the wake.
//!
//! The broken copies each test catches come from the PR's mutation run.

mod common;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use common::{
    Ev, Knobs, Msg, Oops, Pipe, Plan, Req, Rig, Turn, Wire, assert_ka5, panics_in, paused_runtime,
    spec, st,
};
use kui_app::testing::{Env, Harness};
use kui_core::cells::Changes;
use kui_core::inbox::{Inbox, Never};
use kui_tokio::Scope;
use kui_tokio::link::{Gen, Link, Phase, Retry, State, Why};

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The Latest's value as the harness window's drain captured it, checked
/// against the probe.
fn latest_matches(harness: &mut Harness, latest: &kui_core::cells::Latest<State>, rig: &Rig) {
    harness.step();
    let seen = harness.edit(|lease| latest.get(lease));
    assert_eq!(seen, rig.state(), "the Latest and the probe disagree");
}

/// Test 1: a refusal, a hang, no open, an open, items, Stale, dead, a
/// reconnect, an error item, a clean finish, `Stop` and a restart. The
/// `Latest` and the probe agree at each step, and the ordered inbox sees
/// every transition, `Live{g}` between generation g-1's last value and
/// g's first (KA5).
#[test]
fn every_phase_through_real_io_shapes() {
    let mut harness = Harness::new(Env::PANEL, ());
    let (latest, tx) = harness.latest(State::START);
    let wire = Wire::new();
    wire.plan(Plan::Refuse);
    wire.plan(Plan::Hang);
    let beats = wire.open();
    let pipes: Vec<Pipe> = (0..5).map(|_| wire.open()).collect();
    let spec = spec()
        .connect_timeout(Some(secs(2)))
        .open_timeout(Some(secs(3)))
        .stale_after(Some(secs(2)))
        .dead_after(Some(secs(5)))
        .publish(tx);
    let mut rig = Rig::new(wire.clone(), spec, 64, Knobs::default());

    // A refusal: a backoff wait.
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Failed, 1, 0));
    latest_matches(&mut harness, &latest, &rig);
    // A hang: the connect timeout.
    assert!(rig.until(secs(2), |rig| rig.wire.connects() == 2));
    assert!(rig.until(secs(3), |rig| rig.state().why() == Why::TimedOut));
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::TimedOut, 2, 0));
    latest_matches(&mut harness, &latest, &rig);
    // Connected, but no item opens it: the open timeout.
    assert!(rig.until(secs(4), |rig| rig.wire.connects() == 3));
    beats.send(Msg::Beat);
    beats.send(Msg::Beat);
    rig.settle();
    assert_eq!(rig.received(), 2, "an item that does not open still counts");
    assert_eq!(rig.last_rx(), None, "and never as delivered");
    assert!(rig.until(secs(4), |rig| rig.wire.connects() == 3
        && rig.state().attempt() == 3));
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::TimedOut, 3, 0));
    assert!(beats.dropped());
    latest_matches(&mut harness, &latest, &rig);
    // An open, items.
    assert!(rig.until(secs(5), |rig| rig.wire.connects() == 4));
    pipes[0].data([1, 2, 3]);
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 3, 1));
    latest_matches(&mut harness, &latest, &rig);
    // Stale, then Live on the next item.
    rig.run(secs(2));
    assert_eq!(rig.state(), st(Phase::Stale, Why::Silent, 3, 1));
    latest_matches(&mut harness, &latest, &rig);
    pipes[0].data([4]);
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 3, 1));
    latest_matches(&mut harness, &latest, &rig);
    // Dead: a reconnect.
    rig.run(secs(5));
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Silent, 4, 1));
    latest_matches(&mut harness, &latest, &rig);
    assert!(pipes[0].dropped());
    // An error item.
    assert!(rig.until(secs(5), |rig| rig.wire.connects() == 5));
    pipes[1].data([10]);
    pipes[1].fail(Oops(9));
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Failed, 5, 2));
    latest_matches(&mut harness, &latest, &rig);
    // A clean finish.
    assert!(rig.until(secs(5), |rig| rig.wire.connects() == 6));
    pipes[2].data([20]);
    pipes[2].finish();
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Ended, 6, 3));
    latest_matches(&mut harness, &latest, &rig);
    // Stop.
    assert!(rig.until(secs(5), |rig| rig.wire.connects() == 7));
    pipes[3].data([30]);
    pipes[3].send(Msg::Bye(Retry::Stop(7)));
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Closed, Why::Stopped(7), 6, 4));
    latest_matches(&mut harness, &latest, &rig);
    rig.run(secs(30));
    assert_eq!(rig.wire.connects(), 7, "Closed opens nothing");
    // A restart.
    rig.link().restart();
    rig.settle();
    assert_eq!(rig.wire.connects(), 8);
    assert_eq!(rig.state(), st(Phase::Connecting, Why::Asked, 0, 4));
    pipes[4].data([40]);
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 5));
    latest_matches(&mut harness, &latest, &rig);

    rig.drain_all();
    every_phase_was_delivered(&rig);
}

/// What test 1's ordered inbox and `classify` saw.
fn every_phase_was_delivered(rig: &Rig) {
    assert_eq!(
        rig.ends(),
        [
            "refused",
            "timeout-connect",
            "timeout-open",
            "silent",
            "failed",
            "finished"
        ]
    );
    assert_eq!(
        rig.states(),
        [
            st(Phase::Reconnecting, Why::Failed, 1, 0),
            st(Phase::Reconnecting, Why::TimedOut, 2, 0),
            st(Phase::Reconnecting, Why::TimedOut, 3, 0),
            st(Phase::Live, Why::None, 3, 1),
            st(Phase::Stale, Why::Silent, 3, 1),
            st(Phase::Live, Why::None, 3, 1),
            st(Phase::Stale, Why::Silent, 3, 1),
            st(Phase::Reconnecting, Why::Silent, 4, 1),
            st(Phase::Live, Why::None, 4, 2),
            st(Phase::Reconnecting, Why::Failed, 5, 2),
            st(Phase::Live, Why::None, 5, 3),
            st(Phase::Reconnecting, Why::Ended, 6, 3),
            st(Phase::Live, Why::None, 6, 4),
            st(Phase::Closed, Why::Stopped(7), 6, 4),
            st(Phase::Connecting, Why::Asked, 0, 4),
            st(Phase::Live, Why::None, 0, 5),
        ]
    );
    let g = Gen;
    assert_eq!(
        rig.data(),
        [
            (1, g(1)),
            (2, g(1)),
            (3, g(1)),
            (4, g(1)),
            (10, g(2)),
            (20, g(3)),
            (30, g(4)),
            (40, g(5))
        ]
    );
    assert_ka5(&rig.seen);
}

/// Test 2 (KA3): one request per open, with the newest want and the
/// attempt; two wants while Reconnecting give one request, with the
/// second; an equal want reopens; a want set every frame while an open is
/// in flight leaves that one open, then one more with the newest.
#[test]
fn each_open_requests_the_newest_want_once() {
    let wire = Wire::new();
    wire.plan(Plan::Refuse);
    let first = wire.open();
    let knobs = Knobs {
        retry: |_, _| Retry::After(secs(5)),
        ..Knobs::default()
    };
    let spec = spec().open_timeout(Some(secs(30)));
    let mut rig = Rig::new(wire.clone(), spec, 64, knobs);
    let req = |want, attempt| Req { want, attempt };

    rig.settle();
    rig.run(secs(5));
    first.data([1]);
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 1, 1));
    assert_eq!(wire.requests(), [req(1, 0), req(1, 1)]);

    // Two wants during a wait: one request, with the second.
    first.fail(Oops(2));
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Failed, 2, 1));
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    rig.link().set_want(3).expect("the link runs");
    rig.settle();
    assert_eq!(wire.connects(), 2, "a want does not cut a wait");
    let second = wire.open();
    assert!(rig.until(secs(6), |rig| rig.wire.connects() == 3));
    assert_eq!(wire.requests()[2], req(3, 2));
    second.data([2]);
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 2, 2));

    // An equal want reopens, at once.
    let third = wire.open();
    rig.link().set_want(3).expect("the link runs");
    rig.settle();
    assert_eq!(wire.requests()[3], req(3, 2));
    assert!(second.dropped());
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Want, 2, 2));

    // A want every frame while the open is in flight: no other open.
    for frame in 0..60 {
        rig.link().set_want(100 + frame).expect("the link runs");
        rig.run(ms(8));
    }
    assert_eq!(wire.connects(), 4, "one open in flight");
    let fourth = wire.open();
    third.data([3]);
    rig.settle();
    assert_eq!(wire.connects(), 5, "then one more, with the newest want");
    assert_eq!(wire.requests()[4], req(159, 2));
    assert!(third.dropped());
    fourth.data([4]);
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 2, 4));
    rig.drain_all();
    assert_ka5(&rig.seen);
}

/// Test 3: a want reopens at once with no wait, and the old stream is
/// dropped before the new one's `Live{g+1}`: no old item after it.
#[test]
fn break_before_make_reopens_at_once() {
    let wire = Wire::new();
    let old = wire.open();
    let mut rig = Rig::new(wire.clone(), spec(), 64, Knobs::default());
    rig.settle();
    old.data([1, 2]);
    rig.settle();
    let new = wire.open();
    let at = rig.now();
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    assert_eq!(rig.now(), at, "no wait");
    assert_eq!(
        wire.requests().last(),
        Some(&Req {
            want: 2,
            attempt: 0
        })
    );
    assert!(old.dropped(), "dropped before the new stream opens");
    old.data([3]);
    new.data([10, 11]);
    rig.settle();
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Reconnecting, Why::Want, 0, 1),
            st(Phase::Live, Why::None, 0, 2)
        ]
    );
    assert_eq!(
        rig.data(),
        [(1, Gen(1)), (2, Gen(1)), (10, Gen(2)), (11, Gen(2))]
    );
    assert_eq!(
        rig.received(),
        4,
        "the old stream's third item was never read"
    );
    assert_ka5(&rig.seen);
}

/// Test 4: `last_rx` does not move for a pending item and moves for a
/// heartbeat that pushes nothing; `received` counts every read, pending
/// ones too; another thread reads the probe throughout; the reads wake
/// nothing and mark nothing in a window.
#[test]
fn the_probe_reads_the_link() {
    let mut harness = Harness::new(Env::PANEL, ());
    let (_latest, tx) = harness.latest(State::START);
    let wire = Wire::new();
    let pipe = wire.open();
    let mut rig = Rig::new(wire.clone(), spec().publish(tx), 3, Knobs::default());
    let probe = rig.link().probe().clone();
    let (quit, started) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let reader = std::thread::spawn({
        let (probe, quit, started) = (probe.clone(), Arc::clone(&quit), Arc::clone(&started));
        move || {
            let (mut reads, mut generation, mut received) = (0_u64, Gen(0), 0);
            loop {
                let state = probe.state();
                assert!(state.generation() >= generation, "{state:?}");
                assert!(probe.received() >= received);
                (generation, received) = (state.generation(), probe.received());
                reads += 1;
                started.store(true, Ordering::Relaxed);
                if quit.load(Ordering::Relaxed) {
                    return reads;
                }
            }
        }
    });
    while !started.load(Ordering::Relaxed) {
        std::thread::yield_now();
    }

    rig.settle();
    let t1 = rig.now();
    pipe.data([1]);
    rig.settle();
    rig.run(secs(1));
    let t2 = rig.now();
    pipe.data([2]);
    rig.settle();
    assert_eq!(rig.last_rx(), Some(t2));
    rig.run(secs(1));
    pipe.data([3]);
    rig.settle();
    assert_eq!(
        (rig.received(), rig.last_rx()),
        (3, Some(t2)),
        "the third item waits for the full inbox: read, not delivered"
    );
    let t3 = rig.now();
    rig.run(secs(1));
    rig.drain();
    assert_eq!(rig.last_rx(), Some(t3), "delivered: its read time");
    rig.run(secs(1));
    let t5 = rig.now();
    pipe.send(Msg::Beat);
    rig.settle();
    assert_eq!(
        (rig.received(), rig.last_rx()),
        (4, Some(t5)),
        "a heartbeat"
    );
    rig.drain();
    assert_eq!(rig.data(), [(1, Gen(1)), (2, Gen(1)), (3, Gen(1))]);
    assert!(t1 < t2);

    // The reads wake and mark nothing: the window stays idle.
    harness.steps(20);
    for refresh in 0..30 {
        for _ in 0..100 {
            std::hint::black_box((probe.state(), probe.last_rx(), probe.received()));
        }
        let step = harness.step();
        assert!(
            step.builds == 0 && step.frames == 0 && step.visits.ingests() == 0,
            "refresh {refresh}: {step:?}"
        );
        assert!(!harness.link_running() && harness.armed().is_none());
    }
    quit.store(true, Ordering::Relaxed);
    assert!(reader.join().expect("the reader") > 0);
}

/// Test 5 (G7): a full inbox of 4 undrained for 10 s, with stale 2 s and
/// dead 5 s: no reconnect; four items read (`Live` takes a slot, one
/// pending); `Stale(Paused)` at 2 s, on another thread too; `last_rx`
/// frozen; Live on the first read after the drain; every item delivered
/// in order.
#[test]
fn a_full_sink_pauses_the_read_without_a_reconnect() {
    let wire = Wire::new();
    let pipe = wire.open();
    let spec = spec().stale_after(Some(secs(2))).dead_after(Some(secs(5)));
    let mut rig = Rig::new(wire.clone(), spec, 4, Knobs::default());
    rig.settle();
    let t0 = rig.now();
    pipe.data(1..=10);
    rig.settle();
    assert_eq!(rig.received(), 4);
    assert_eq!(rig.last_rx(), Some(t0));
    rig.run(secs(2));
    let probe = rig.link().probe().clone();
    let elsewhere = std::thread::spawn(move || probe.state())
        .join()
        .expect("the reader");
    assert_eq!(elsewhere, st(Phase::Stale, Why::Paused, 0, 1));
    rig.run(secs(8));
    assert_eq!(wire.connects(), 1, "no reconnect");
    assert!(rig.ends().is_empty());
    assert_eq!(rig.state(), st(Phase::Stale, Why::Paused, 0, 1));
    assert_eq!(rig.last_rx(), Some(t0), "frozen through the pause");
    assert_eq!(rig.received(), 4);

    rig.drain();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 1));
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Stale, Why::Paused, 0, 1),
            st(Phase::Live, Why::None, 0, 1),
        ]
    );
    let all: Vec<_> = (1..=10).map(|v| (v, Gen(1))).collect();
    assert_eq!(rig.data(), all, "none dropped, in order");
    assert_ka5(&rig.seen);
}

/// Test 6: a sink removed with an item pending answers `Gone`: the item
/// counts as delivered, the link reads on, no panic. A state that owns
/// both the inbox and the link, removed: the task ends within the grace.
#[test]
fn a_closed_sink_counts_as_delivered_and_a_removed_owner_ends_the_task() {
    // The inbox's state removed while the link lives.
    let mut harness = Harness::new(Env::PANEL, ());
    let changes = harness.core().changes().clone();
    let (inbox, tx) = Inbox::new(&changes, 2, Never);
    let sinks = harness.edit(|lease| {
        let st = lease.insert_state(|_| ());
        lease.own_inbox(inbox, st, |_: &mut (), _, _: &mut Ev| {});
        st
    });
    let wire = Wire::new();
    let pipe = wire.open();
    let mut rig = Rig::with_inbox(wire.clone(), spec(), None, tx, changes, Knobs::default());
    let panics = panics_in(|| {
        rig.settle();
        pipe.data([1, 2]);
        rig.settle();
        assert_eq!(rig.received(), 2);
        let pending = rig.now();
        rig.run(secs(1));
        assert!(harness.edit(|lease| lease.remove_state(sinks)));
        rig.settle();
        assert_eq!(rig.last_rx(), Some(pending), "the pending item counts");
        pipe.data([3]);
        rig.settle();
        assert_eq!(rig.last_rx(), Some(rig.now()), "and the link reads on");
        assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 1));
    });
    assert_eq!(panics, Vec::<String>::new());
    let probe = rig.link().probe().clone();
    drop(rig.link.take());
    rig.run(ms(250));
    assert_eq!(rig.scope.live(), 0, "the task ended within the grace");
    assert!(pipe.dropped());
    assert_eq!(probe.state(), st(Phase::Closed, Why::Cancelled, 0, 1));

    // One state owns the inbox and the link.
    struct Owner {
        _link: Link<u64>,
    }
    let rt = paused_runtime();
    let scope = Scope::new(rt.handle());
    let mut harness = Harness::new(Env::PANEL, ());
    let (inbox, tx) = Inbox::new(harness.core().changes(), 2, Never);
    let wire = Wire::new();
    let pipe = wire.open();
    let feed = common::Feed::new(tx, Knobs::default(), Arc::default());
    let link = Link::open(&scope, wire, feed, 1, spec()).expect("an open scope");
    let owner = harness.edit(|lease| {
        let st = lease.insert_state(|_| Owner { _link: link });
        lease.own_inbox(inbox, st, |_: &mut Owner, _, _: &mut Ev| {});
        st
    });
    let panics = panics_in(|| {
        rt.block_on(async { tokio::time::sleep(ms(1)).await });
        pipe.data([1, 2, 3]);
        rt.block_on(async { tokio::time::sleep(ms(1)).await });
        assert_eq!(scope.live(), 1);
        assert!(harness.edit(|lease| lease.remove_state(owner)));
        rt.block_on(async { tokio::time::sleep(ms(250)).await });
    });
    assert_eq!(panics, Vec::<String>::new());
    assert_eq!(scope.live(), 0, "the task ended within the grace");
    assert!(pipe.dropped());
}

/// Test 7: an epoch item gives `Live{g+1}` before that item, which is
/// delivered at g+1.
#[test]
fn a_new_generation_comes_before_its_first_item() {
    let wire = Wire::new();
    let pipe = wire.open();
    let mut rig = Rig::new(wire.clone(), spec(), 64, Knobs::default());
    rig.settle();
    pipe.data([1]);
    pipe.send(Msg::Epoch(5));
    pipe.data([6]);
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 2));
    rig.drain_all();
    let live = |g| Ev::State(st(Phase::Live, Why::None, 0, g));
    let data = |v, g, n| Ev::Data {
        v,
        generation: Gen(g),
        n,
    };
    assert_eq!(
        rig.seen,
        [
            live(1),
            data(1, 1, 1),
            live(2),
            data(5, 2, 2),
            data(6, 2, 3)
        ]
    );
}

/// Test 7: a second `NewGen` for one item panics in debug.
#[cfg(debug_assertions)]
#[test]
fn a_second_new_generation_for_one_item_panics_in_debug() {
    let wire = Wire::new();
    let pipe = wire.open();
    let knobs = Knobs {
        newgen_twice: true,
        ..Knobs::default()
    };
    let rig = Rig::new(wire, spec(), 64, knobs);
    let panics = panics_in(|| {
        rig.settle();
        pipe.send(Msg::Epoch(5));
        rig.settle();
    });
    assert!(
        panics.iter().any(|m| m.contains("a second NewGen")),
        "{panics:?}"
    );
}

/// Test 8: two wants with a full sink give one reopen with the second;
/// the pending old item is delivered, then the new `Live`, with nothing
/// read from the new stream while anything waits.
#[test]
fn a_double_want_with_a_full_sink() {
    let wire = Wire::new();
    let old = wire.open();
    let mut rig = Rig::new(wire.clone(), spec(), 2, Knobs::default());
    rig.settle();
    old.data([1, 2]);
    rig.settle();
    assert_eq!(rig.received(), 2, "Live and the first item fill it");
    let new = wire.open();
    rig.link().set_want(2).expect("the link runs");
    rig.link().set_want(3).expect("the link runs");
    rig.settle();
    assert_eq!(
        wire.requests(),
        [
            Req {
                want: 1,
                attempt: 0
            },
            Req {
                want: 3,
                attempt: 0
            }
        ]
    );
    assert!(old.dropped());
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Want, 0, 1));
    new.data([10]);
    rig.settle();
    assert_eq!(rig.received(), 2, "nothing read while an item waits");
    rig.drain_all();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 2));
    assert_eq!(rig.data(), [(1, Gen(1)), (2, Gen(1)), (10, Gen(2))]);
    assert_ka5(&rig.seen);
}

/// How a test frees the inbox: one event at a time, or all at once.
#[derive(Clone, Copy, Debug)]
enum Frees {
    One,
    All,
}

fn free(rig: &mut Rig, frees: Frees) {
    match frees {
        Frees::One => {
            rig.drain_some(1);
        }
        Frees::All => {
            rig.drain();
        }
    }
}

/// The probe reads Live only for a `Live` the inbox took.
fn live_only_once_delivered(rig: &Rig) {
    let state = rig.state();
    if state.is_live() {
        assert!(
            rig.taken().contains(&state),
            "the probe reads {state:?}, which the inbox never took"
        );
    }
}

/// Test 8: an open's `Live`, and a new generation's, refused by a full
/// inbox, with the inbox freed one event at a time or all at once: the
/// probe reads each `Live` only once the inbox took it, and each item
/// after its `Live`.
#[test]
fn a_refused_live_waits_with_its_item() {
    for frees in [Frees::One, Frees::All] {
        let wire = Wire::new();
        let pipe = wire.open();
        let mut rig = Rig::new(wire.clone(), spec(), 2, Knobs::default());
        rig.fill();
        rig.settle();
        assert_eq!(rig.state(), State::START, "{frees:?}: the Live waits");
        pipe.data([1]);
        rig.settle();
        assert_eq!(rig.received(), 0, "{frees:?}: nothing read while it waits");
        while rig.data().is_empty() {
            free(&mut rig, frees);
            live_only_once_delivered(&rig);
        }
        assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 1));
        rig.fill();
        pipe.send(Msg::Epoch(5));
        rig.settle();
        assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 1), "{frees:?}");
        while rig.data().len() < 2 {
            free(&mut rig, frees);
            live_only_once_delivered(&rig);
        }
        assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 2), "{frees:?}");
        rig.drain_all();
        assert_eq!(rig.data(), [(1, Gen(1)), (5, Gen(2))], "{frees:?}");
        assert_ka5(&rig.seen);
    }
}

/// Test 8: with the read paused by a full inbox, a want's new stream
/// waits 40 s without an open timeout (5 s, then 30 s), and opens once
/// after the drain.
#[test]
fn a_paused_read_holds_the_open_timeout() {
    for timeout in [secs(5), secs(30)] {
        let wire = Wire::new();
        let old = wire.open();
        let spec = spec().open_timeout(Some(timeout));
        let mut rig = Rig::new(wire.clone(), spec, 2, Knobs::default());
        rig.settle();
        old.data([1, 2]);
        rig.settle();
        let new = wire.open();
        rig.link().set_want(2).expect("the link runs");
        rig.run(secs(40));
        assert!(rig.ends().is_empty(), "{timeout:?}: {:?}", rig.ends());
        assert_eq!(wire.connects(), 2);
        rig.drain_all();
        new.data([9]);
        rig.settle();
        assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 2), "{timeout:?}");
        assert_eq!(wire.connects(), 2, "{timeout:?}: exactly one open");
        rig.drain_all();
        assert_eq!(rig.data(), [(1, Gen(1)), (2, Gen(1)), (9, Gen(2))]);
    }
}

/// Test 8: an item held by a full inbox, then a wake, three refused
/// connects and an open: the pending FIFO keeps one later state, the
/// newest (MT-D1 §3.2: a state coalesces only into a state at the tail,
/// so the FIFO never passes three entries). With no open timeout the open
/// is Live at once, so the wake's and the refusals' states coalesce into
/// the new `Live`: the ordered sink sees none of them, while the probe
/// read each at once. After the drain: the held item, `Live{2}`, then the
/// new stream's first item.
#[test]
fn a_full_sink_keeps_only_the_newest_later_state() {
    let wire = Wire::new();
    let old = wire.open();
    let mut rig = Rig::new(wire.clone(), spec(), 2, Knobs::default());
    rig.settle();
    old.data([1, 2]);
    rig.settle();
    for _ in 0..3 {
        wire.plan(Plan::Refuse);
    }
    let new = wire.open();
    rig.link().woke();
    rig.run(secs(30));
    assert_eq!(
        wire.connects(),
        5,
        "the wake's three refused connects, then the open"
    );
    assert_eq!(rig.ends(), ["refused"; 3]);
    assert_eq!(
        rig.state(),
        st(Phase::Reconnecting, Why::Failed, 3, 1),
        "the new Live waits behind the held item"
    );
    rig.drain_all();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 3, 2));
    new.data([10]);
    rig.settle();
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Live, Why::None, 3, 2)
        ]
    );
    assert_eq!(rig.data(), [(1, Gen(1)), (2, Gen(1)), (10, Gen(2))]);
    assert_ka5(&rig.seen);
}

/// What overtakes a refused `Live`.
#[derive(Clone, Copy, Debug)]
enum Overtake {
    Woke,
    Want,
    Stale,
}

/// Test 8 (a)-(c): an open's `Live{1}` refused, then a wake, a want, or
/// the stale clock with a silent server, then the inbox freed one event
/// at a time: the probe never reads Live until the next open's `Live` is
/// delivered (for the stale clock, until the next item read). After the
/// wake `last_rx` stays `None`.
#[test]
fn an_overtaken_live_never_reaches_the_probe() {
    for overtake in [Overtake::Woke, Overtake::Want, Overtake::Stale] {
        let wire = Wire::new();
        let old = wire.open();
        let spec = spec().stale_after(Some(secs(2)));
        let mut rig = Rig::new(wire.clone(), spec, 2, Knobs::default());
        rig.fill();
        rig.settle();
        let new = wire.open();
        match overtake {
            Overtake::Woke => rig.link().woke(),
            Overtake::Want => rig.link().set_want(2).expect("the link runs"),
            Overtake::Stale => rig.run(secs(3)),
        }
        rig.settle();
        let mut next = None;
        for _ in 0..8 {
            assert!(
                !rig.state().is_live(),
                "{overtake:?}: the probe reads {:?}",
                rig.state()
            );
            assert_eq!(rig.last_rx(), None, "{overtake:?}");
            free(&mut rig, Frees::One);
            let taken = rig.taken();
            if let Some(live) = taken.iter().find(|s| s.generation() == Gen(2)) {
                next = Some(*live);
                break;
            }
            if matches!(overtake, Overtake::Stale) && taken.len() >= 2 {
                break;
            }
        }
        match overtake {
            Overtake::Woke | Overtake::Want => {
                let live = next.expect("the next open's Live");
                assert!(live.is_live(), "{overtake:?}: {live:?}");
                assert_eq!(rig.state(), live, "{overtake:?}");
                new.data([7]);
                rig.drain_all();
                assert!(rig.last_rx().is_some(), "{overtake:?}");
            }
            Overtake::Stale => {
                rig.drain_all();
                assert_eq!(rig.state(), st(Phase::Stale, Why::Paused, 0, 1));
                old.data([3]);
                rig.settle();
                assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 1));
            }
        }
    }
}

/// Test 8 (a): a wake with a plain item of the old stream pending: the
/// item is delivered, for order, and moves no `last_rx`, whether the
/// reconnect hangs or a new stream is already held when it goes out.
/// Then the new stream's first item sets `last_rx`.
#[test]
fn a_woken_links_pending_item_moves_no_last_rx() {
    for reopened in [false, true] {
        let wire = Wire::new();
        let old = wire.open();
        let mut rig = Rig::new(wire.clone(), spec(), 2, Knobs::default());
        rig.settle();
        old.data([1, 2]);
        rig.settle();
        assert_eq!(rig.received(), 2);
        let new = if reopened {
            Some(wire.open())
        } else {
            wire.plan(Plan::Hang);
            None
        };
        rig.link().woke();
        assert_eq!(rig.last_rx(), None);
        rig.settle();
        assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Woke, 0, 1));
        rig.drain_all();
        assert_eq!(
            rig.data(),
            [(1, Gen(1)), (2, Gen(1))],
            "reopened {reopened}: delivered, for order"
        );
        assert_eq!(rig.last_rx(), None, "reopened {reopened}: but not as fresh");
        let Some(new) = new else {
            assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Woke, 0, 1));
            continue;
        };
        assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 2));
        rig.run(secs(1));
        let first = rig.now();
        new.data([7]);
        rig.settle();
        assert_eq!(rig.last_rx(), Some(first));
    }
}

/// Test 12: an always-ready stream with a protocol that pushes nothing:
/// a second task on the same current-thread runtime runs between the
/// link's polls, never more than 32 items apart, and a want, a wake and
/// a cancel each take effect within 32 items. Also for a stream that is
/// `Pending` for a moment every 16 items: the cap counts a whole poll,
/// not one round of it.
#[test]
fn an_always_ready_stream_yields_every_32_items() {
    for every in [None, Some(16)] {
        let wire = every.map_or_else(Wire::endless, Wire::hiccups);
        yields_every_32_items(wire);
    }
}

fn yields_every_32_items(wire: Wire) {
    let knobs = Knobs {
        push_data: false,
        ..Knobs::default()
    };
    let mut rig = Rig::new(wire, spec(), 64, knobs);
    let mut link = rig.link.take();
    let probe = link.as_ref().expect("the link").probe().clone();
    let wire = rig.wire.clone();
    let other = rig.rt.spawn(async move {
        let (mut widest, mut last) = (0, probe.received());
        let mut acted: Option<(&str, u64)> = None;
        let mut handled = Vec::new();
        for turn in 0..300 {
            Turn(false).await;
            let now = probe.received();
            widest = widest.max(now - last);
            last = now;
            if let Some((what, at)) = acted {
                let done = match what {
                    "want" => wire.connects() == 2,
                    "woke" => wire.connects() == 3,
                    _ => probe.state().phase() == Phase::Closed,
                };
                if done {
                    handled.push((what, now - at));
                    acted = None;
                }
            }
            match turn {
                50 => {
                    let link = link.as_mut().expect("the link");
                    link.set_want(2).expect("the link runs");
                    acted = Some(("want", now));
                }
                100 => {
                    link.as_mut().expect("the link").woke();
                    acted = Some(("woke", now));
                }
                150 => {
                    link = None;
                    acted = Some(("cancel", now));
                }
                _ => {}
            }
        }
        (widest, handled)
    });
    let (widest, handled) = rig.rt.block_on(other).expect("the other task");
    assert!(widest > 0 && widest <= 32, "{widest} items between turns");
    assert_eq!(handled.len(), 3, "{handled:?}");
    for (what, items) in handled {
        assert!(items <= 32, "{what} took {items} items");
    }
}

/// Test 13: with the supervisor not polled, the probe reads `Stale(Woke)`
/// and no `last_rx` on the line after `woke()`, on another thread too;
/// after the answer, `Reconnecting(Woke)` at attempt 0, in the inbox after
/// the data that waited, and a reconnect with no wait.
#[test]
fn a_wake_reads_stale_at_once_on_every_thread() {
    let wire = Wire::new();
    wire.plan(Plan::Refuse);
    let pipe = wire.open();
    let mut rig = Rig::new(wire.clone(), spec(), 64, Knobs::default());
    assert!(rig.until(secs(2), |rig| rig.wire.connects() == 2));
    pipe.data([1, 2]);
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 1, 1));
    assert!(rig.last_rx().is_some());
    wire.plan(Plan::Hang);
    rig.link().woke();
    let woke = st(Phase::Stale, Why::Woke, 1, 1);
    assert_eq!((rig.state(), rig.last_rx()), (woke, None));
    let probe = rig.link().probe().clone();
    let elsewhere = std::thread::spawn(move || (probe.state(), probe.last_rx()))
        .join()
        .expect("the reader");
    assert_eq!(elsewhere, (woke, None));
    let at = rig.now();
    rig.settle();
    assert_eq!(rig.now(), at);
    assert_eq!(wire.connects(), 3, "a reconnect with no wait");
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Woke, 0, 1));
    assert_eq!(rig.last_rx(), None);
    rig.drain_all();
    let data = |v, n| Ev::Data {
        v,
        generation: Gen(1),
        n,
    };
    assert_eq!(
        rig.seen[1..],
        [
            Ev::State(st(Phase::Live, Why::None, 1, 1)),
            data(1, 1),
            data(2, 2),
            Ev::State(st(Phase::Reconnecting, Why::Woke, 0, 1)),
        ],
        "after the data that waited"
    );
}

/// Test 13: a wake while Closed: the probe reads Closed, the wake is
/// answered at one poll; a restart reaches Live, and `last_rx` is the new
/// stream's first delivered item.
#[test]
fn a_wake_while_closed_is_answered_and_a_restart_reaches_live() {
    let wire = Wire::new();
    let old = wire.open();
    let mut rig = Rig::new(wire.clone(), spec(), 64, Knobs::default());
    rig.settle();
    old.data([1]);
    old.send(Msg::Bye(Retry::Stop(3)));
    rig.settle();
    let closed = st(Phase::Closed, Why::Stopped(3), 0, 1);
    assert_eq!(rig.state(), closed);
    rig.link().woke();
    assert_eq!((rig.state(), rig.last_rx()), (closed, None));
    rig.settle();
    assert_eq!((rig.state(), rig.last_rx()), (closed, None));
    assert_eq!(wire.connects(), 1, "a wake opens no Closed link");
    let new = wire.open();
    rig.link().restart();
    rig.settle();
    rig.run(secs(1));
    let first = rig.now();
    new.data([5]);
    rig.settle();
    assert!(rig.state().is_live(), "{:?}", rig.state());
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 2));
    assert_eq!(rig.last_rx(), Some(first));
}

/// Test 13: only the supervisor writes the state word. A UI end that
/// wakes the link flat out, while the link renews its generation at every
/// item on a worker, never makes a reader see the generation fall. The
/// control, a UI end that stores `Stale(Woke)` over the word, is seen
/// falling thousands of times in 200,000 wakes (one reader saw 72 falls
/// in 20,000, 6,760 in 200,000, in a mutation run).
#[test]
fn a_wake_never_steps_the_generation_back() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let scope = Scope::new(rt.handle());
    let changes = Changes::new(8, || {});
    let (_inbox, tx) = Inbox::new(&changes, 4, Never);
    let knobs = Knobs {
        push_data: false,
        push_states: false,
        epochs: true,
        ..Knobs::default()
    };
    let feed = common::Feed::new(tx, knobs, Arc::default());
    let mut link = Link::open(&scope, Wire::endless(), feed, 1, spec()).expect("an open scope");
    let probe = link.probe().clone();
    while probe.state().generation() < Gen(10) {
        std::thread::yield_now();
    }
    let stop = Arc::new(AtomicBool::new(false));
    // Each reader makes its first read before the wakes start, and the
    // wakes go on until both readers read through them and the link
    // renewed its generation: a loaded machine cannot fail the test by
    // starting a reader late, nor pass it with no reads to check.
    let gate = Arc::new(Barrier::new(3));
    let counts: Arc<[AtomicU64; 2]> = Arc::default();
    let readers: Vec<_> = (0..2)
        .map(|i| {
            let (probe, stop) = (probe.clone(), Arc::clone(&stop));
            let (gate, counts) = (Arc::clone(&gate), Arc::clone(&counts));
            std::thread::spawn(move || {
                let (mut reads, mut last) = (1_u64, probe.state().generation());
                counts[i].store(reads, Ordering::Relaxed);
                gate.wait();
                while !stop.load(Ordering::Relaxed) {
                    let generation = probe.state().generation();
                    assert!(generation >= last, "{} after {}", generation.0, last.0);
                    last = generation;
                    reads += 1;
                    counts[i].store(reads, Ordering::Relaxed);
                }
                reads
            })
        })
        .collect();
    gate.wait();
    let start = probe.state().generation();
    let before = counts.each_ref().map(|c| c.load(Ordering::Relaxed));
    let done = || {
        let read = |(c, b): (&AtomicU64, u64)| c.load(Ordering::Relaxed) - b >= 1_000;
        counts.iter().zip(before).all(read) && probe.state().generation().0 > start.0 + 100
    };
    // Past the 200,000 wakes, a bound on the wait for a starved thread
    // (reaching it fails the asserts below with what was missing); a
    // reader that saw the generation fall has ended, and ends the wait.
    let give_up = Instant::now() + Duration::from_mins(1);
    let ended = || readers.iter().any(std::thread::JoinHandle::is_finished);
    let mut wakes = 0_u32;
    while wakes < 200_000 || !(done() || ended() || Instant::now() >= give_up) {
        link.woke();
        std::hint::spin_loop();
        wakes += 1;
    }
    stop.store(true, Ordering::Relaxed);
    for (reader, b) in readers.into_iter().zip(before) {
        let reads = reader.join().expect("the generation fell");
        assert!(
            reads - b >= 1_000,
            "a reader made {} reads through {wakes} wakes",
            reads - b
        );
    }
    assert!(
        probe.state().generation().0 > start.0 + 100,
        "the link renewed its generation while woken: {start:?} to {:?}",
        probe.state().generation()
    );
}

/// Test 15: polling the supervisor on a frame-path thread panics in
/// debug, before it does anything; every other test polls it unmarked.
/// The panic must come from the supervisor's own check: the control's
/// `Newest` end, polled next, carries the same check.
#[cfg(debug_assertions)]
#[test]
fn the_supervisor_refuses_a_frame_path_thread() {
    let wire = Wire::new();
    let _pipe = wire.open();
    let rig = Rig::new(wire.clone(), spec(), 8, Knobs::default());
    let panics = panics_in(|| {
        let _path = kui_types::FramePath::Ui.enter();
        rig.settle();
    });
    assert!(
        panics.iter().any(
            |m| m.contains("polled on a frame-path thread") && m.contains("link/supervisor.rs")
        ),
        "{panics:?}"
    );
    assert_eq!(wire.connects(), 0, "nothing ran past the check");
}

/// Test 8 (KA5 under G7): a held item, then a wake or a want whose reopen
/// is Live at once (no open timeout), then the stale clock before the sink
/// drains. The queued `Live{2}` stays ahead of `Stale(Paused){2}`, so the
/// new generation's first item still comes after its `Live`. With an
/// opening item held too, the FIFO holds four entries:
/// `[held Live{2}, item 5, Live{3}, Stale(Paused){3}]`.
#[test]
fn a_stale_clock_never_replaces_a_queued_live() {
    for by_want in [false, true] {
        let wire = Wire::new();
        let old = wire.open();
        let spec = spec().stale_after(Some(secs(2)));
        let mut rig = Rig::new(wire.clone(), spec, 2, Knobs::default());
        rig.settle();
        old.data([1, 2]);
        rig.settle();
        let new = wire.open();
        if by_want {
            rig.link().set_want(2).expect("the link runs");
        } else {
            rig.link().woke();
        }
        rig.settle();
        rig.run(secs(3));
        rig.drain_all();
        new.data([10]);
        rig.settle();
        rig.drain_all();
        assert_eq!(
            rig.states(),
            [
                st(Phase::Live, Why::None, 0, 1),
                st(Phase::Live, Why::None, 0, 2),
                st(Phase::Stale, Why::Paused, 0, 2),
                st(Phase::Live, Why::None, 0, 2),
            ],
            "by want {by_want}"
        );
        assert_eq!(rig.data(), [(1, Gen(1)), (2, Gen(1)), (10, Gen(2))]);
        assert_ka5(&rig.seen);
    }

    let wire = Wire::new();
    let old = wire.open();
    let spec = spec().stale_after(Some(secs(2)));
    let mut rig = Rig::new(wire.clone(), spec, 2, Knobs::default());
    rig.settle();
    rig.drain_all();
    rig.fill();
    old.send(Msg::Epoch(5));
    rig.settle();
    assert_eq!(rig.received(), 1, "Live{{2}} refused, its item behind it");
    let new = wire.open();
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    rig.run(secs(3));
    rig.drain_all();
    new.data([10]);
    rig.settle();
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Live, Why::None, 0, 2),
            st(Phase::Live, Why::None, 0, 3),
            st(Phase::Stale, Why::Paused, 0, 3),
            st(Phase::Live, Why::None, 0, 3),
        ]
    );
    assert_eq!(rig.data(), [(5, Gen(2)), (10, Gen(3))]);
    assert_ka5(&rig.seen);
}

/// Test 13 (and divergence 2 of the first review): a wake before the
/// supervisor's first poll is answered at that poll, and the link opens
/// once.
#[test]
fn a_wake_before_the_first_poll_opens_once() {
    let wire = Wire::new();
    wire.plan(Plan::Hang);
    let mut rig = Rig::new(wire.clone(), spec(), 8, Knobs::default());
    rig.link().woke();
    assert_eq!((rig.state().why(), rig.last_rx()), (Why::Woke, None));
    rig.settle();
    assert_eq!(wire.connects(), 1);
    assert_eq!(
        wire.requests(),
        [Req {
            want: 1,
            attempt: 0
        }]
    );
    assert_eq!(
        rig.state(),
        State::START,
        "answered: the wake reads no more"
    );
}

/// Test 8: an opening item that starts a new generation, held behind its
/// refused `Live`, when a want drops its stream: the protocol answers
/// `NewGen` and pushes nothing, and the item is dropped (its generation can
/// never be Live), though `received` counted it.
#[test]
fn a_dropped_streams_new_generation_item_is_dropped() {
    let wire = Wire::new();
    let old = wire.open();
    wire.plan(Plan::Hang);
    let spec = spec().open_timeout(Some(secs(5)));
    let mut rig = Rig::new(wire.clone(), spec, 2, Knobs::default());
    rig.fill();
    rig.settle();
    old.send(Msg::Epoch(5));
    rig.settle();
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    rig.drain_all();
    assert_eq!(rig.received(), 1);
    assert_eq!(rig.data(), []);
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Reconnecting, Why::Want, 0, 1),
        ]
    );
    assert_eq!(rig.last_rx(), None);
}

/// `Link::kick` in a backoff wait connects at once with attempt 0.
#[test]
fn a_kick_ends_a_backoff_wait() {
    let wire = Wire::new();
    wire.plan(Plan::Refuse);
    wire.plan(Plan::Hang);
    let mut rig = Rig::new(wire.clone(), spec(), 8, Knobs::default());
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Failed, 1, 0));
    let at = rig.now();
    rig.link().kick();
    rig.settle();
    assert_eq!(rig.now(), at, "no wait");
    assert_eq!(wire.connects(), 2);
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Asked, 0, 0));
}

/// `Link::set_want_with` fills the want in place; the reopen requests it.
#[test]
fn a_want_filled_in_place_reopens_with_it() {
    let wire = Wire::new();
    let _old = wire.open();
    wire.plan(Plan::Hang);
    let mut rig = Rig::new(wire.clone(), spec(), 8, Knobs::default());
    rig.settle();
    rig.link()
        .set_want_with(|want| *want = 7)
        .expect("the link runs");
    rig.settle();
    assert_eq!(
        wire.requests(),
        [
            Req {
                want: 1,
                attempt: 0
            },
            Req {
                want: 7,
                attempt: 0
            }
        ]
    );
}

/// Test 1's shapes, one more: an item read before the open that ends the
/// stream (`Opening::End`) closes it with its retry; it counts in
/// `received`, never in `last_rx`.
#[test]
fn an_item_before_the_open_can_end_the_stream() {
    let wire = Wire::new();
    let pipe = wire.open();
    let spec = spec().open_timeout(Some(secs(5)));
    let rig = Rig::new(wire.clone(), spec, 8, Knobs::default());
    rig.settle();
    pipe.send(Msg::Bye(Retry::Stop(4)));
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Closed, Why::Stopped(4), 0, 0));
    assert!(pipe.dropped());
    assert_eq!((rig.received(), rig.last_rx()), (1, None));
}

/// Test 13: the wake's answer is stored last. A UI end that wakes a Live
/// link and reads its probe until the wake is answered, and a few times
/// after, never reads a Live of the generation it woke, nor a `last_rx`
/// with it. The control, the answer stored before the stream's drop, the
/// word and `last_rx`'s clear, is caught (a mutation run).
#[test]
fn a_woken_probe_never_reads_the_woken_generation() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let scope = Scope::new(rt.handle());
    let changes = Changes::new(8, || {});
    let (_inbox, tx) = Inbox::new(&changes, 4, Never);
    let knobs = Knobs {
        push_data: false,
        push_states: false,
        ..Knobs::default()
    };
    let feed = common::Feed::new(tx, knobs, Arc::default());
    let mut link = Link::open(&scope, Wire::endless(), feed, 1, spec()).expect("an open scope");
    let probe = link.probe().clone();
    let mut reads = 0_u64;
    for _ in 0..20_000 {
        while !probe.state().is_live() || probe.last_rx().is_none() {
            std::hint::spin_loop();
        }
        let woken = probe.state().generation();
        link.woke();
        let mut after = 0;
        while after < 8 {
            let last_rx = probe.last_rx();
            let state = probe.state();
            assert!(
                !(state.is_live() && state.generation() <= woken),
                "{state:?} after a wake of generation {}",
                woken.0
            );
            assert!(
                last_rx.is_none() || state.generation() > woken,
                "a last_rx from before the wake of generation {}: {state:?}",
                woken.0
            );
            if (state.phase(), state.why()) != (Phase::Stale, Why::Woke) {
                after += 1;
            }
            reads += 1;
        }
    }
    assert!(reads > 160_000);
}
