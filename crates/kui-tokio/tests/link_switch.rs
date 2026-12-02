//! MT-3 (MT-D1 §6, tests 1, 3-6 and 9): make-before-break wants through
//! the supervisor, on the scripted transport of `tests/link.rs`. A want on
//! an open stream keeps the old stream read and delivered until the new
//! one opens; the sink sees no gap and `Live{g+1}` between the last old
//! value and the first new one. The old stream ending first (and an end
//! the protocol gives after that), every mid-switch case, a new open that
//! fails, one switch at a time (neither stream holding the other back),
//! the probe's word during a switch, and the side-read facts KUI promises
//! (`Probe::received`).
//!
//! The broken copies each test catches are in the PR's evidence
//! (`target/mt3/mutants.sh`).

mod common;

use std::future::poll_fn;
use std::task::Poll;
use std::time::Duration;

use common::{
    Ev, Knobs, Msg, Oops, Pipe, Plan, Req, Rig, Wire, assert_ka5, lock, spec, st, switch_spec,
};
use kui_tokio::link::{Gen, Phase, Retry, Why};

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The values pushed, with the paused clock at each push.
fn pushed(rig: &Rig) -> Vec<(u64, Duration)> {
    let times = lock(&rig.times);
    let Some(&(_, t0)) = times.first() else {
        return Vec::new();
    };
    times.iter().map(|&(v, at)| (v, at - t0)).collect()
}

/// The longest wait between two pushed values.
fn longest_gap(rig: &Rig) -> Duration {
    pushed(rig)
        .windows(2)
        .map(|w| w[1].1 - w[0].1)
        .max()
        .unwrap_or_default()
}

/// Test 1's script: an old stream ticking every 10 ms, a want, and a new
/// stream whose open item comes 100 ms later. Returns the rig and the old
/// pipe.
fn ticking_switch(make_before_break: bool) -> (Rig, common::Pipe) {
    let wire = Wire::new();
    let old = wire.open();
    let new = wire.open();
    let knobs = Knobs {
        times: true,
        ..Knobs::default()
    };
    let spec = spec()
        .make_before_break(make_before_break)
        .open_timeout(Some(secs(5)));
    let mut rig = Rig::new(wire, spec, 256, knobs);
    rig.settle();
    for v in 1..=10 {
        old.data([v]);
        rig.run(ms(10));
    }
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    for v in 11..=20 {
        old.data([v]);
        rig.run(ms(10));
    }
    new.data([1000]);
    rig.settle();
    // Sent after the switch: never read.
    old.data([21]);
    new.data([1001]);
    rig.settle();
    rig.drain_all();
    (rig, old)
}

/// Test 1: the old stream delivers until the new stream's open; nothing
/// more is read from it after; `Live{2}` sits between the last old value
/// and the first new one. With the old stream ticking every 10 ms and the
/// new open taking 100 ms, no two values are pushed more than a tick
/// apart. With both ready at one instant, the last old value and the first
/// new one are pushed at that instant. The control: break-before-make
/// leaves the sink with no value for the open's 100 ms.
#[test]
fn a_switch_leaves_no_gap_at_the_sink() {
    let (rig, old) = ticking_switch(true);
    assert!(old.dropped(), "the old stream drops at the switch");
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Live, Why::None, 0, 2)
        ]
    );
    let data = rig.data();
    let old_values: Vec<_> = (1..=20).map(|v| (v, Gen(1))).collect();
    assert_eq!(data[..20], old_values[..]);
    assert_eq!(data[20..], [(1000, Gen(2)), (1001, Gen(2))]);
    assert_eq!(old.unread(), 1, "the old value sent after the switch");
    assert_ka5(&rig.seen);
    let gap = longest_gap(&rig);
    assert_eq!(gap, ms(10), "at most one tick between two values");

    // The control: the old stream drops at the want.
    let (rig, old) = ticking_switch(false);
    assert!(old.dropped());
    assert!(
        rig.states()
            .contains(&st(Phase::Reconnecting, Why::Want, 0, 1)),
        "{:?}",
        rig.states()
    );
    let control = longest_gap(&rig);
    assert!(
        control >= ms(100),
        "control: break-before-make's gap is {control:?}"
    );
    eprintln!("test 1: the longest gap {gap:?} switched, {control:?} break-before-make");

    // Zero latency: the old value and the new open at one instant.
    let wire = Wire::new();
    let old = wire.open();
    let new = wire.open();
    let knobs = Knobs {
        times: true,
        ..Knobs::default()
    };
    let mut rig = Rig::new(wire, switch_spec().open_timeout(Some(secs(5))), 64, knobs);
    rig.settle();
    rig.run(ms(10));
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    old.data([1, 2]);
    rig.settle();
    new.data([10]);
    rig.settle();
    rig.drain_all();
    assert_eq!(
        pushed(&rig),
        [
            (1, Duration::ZERO),
            (2, Duration::ZERO),
            (10, Duration::ZERO)
        ],
        "0 ticks between the last old value and the first new one"
    );
    assert_eq!(
        rig.seen
            .iter()
            .filter(|ev| !matches!(ev, Ev::Filler))
            .count(),
        5,
        "Live{{1}}, 1, 2, Live{{2}}, 10: {:?}",
        rig.seen
    );
    assert_ka5(&rig.seen);
}

/// How the old stream ends in test 3.
#[derive(Clone, Copy, Debug)]
enum OldEnd {
    Fails,
    Finishes,
    /// The protocol ends it with a retry that is not a stop.
    Byes,
}

/// Test 3: the old stream ends first. It retires with no `classify`; the
/// state keeps `Live{1}` and the stale clock counts from its last item; a
/// later failure of the new stream takes the break path. And a new stream
/// that opens after the retirement switches with no state between.
#[test]
fn an_old_stream_that_ends_first_retires_and_keeps_live() {
    for end in [OldEnd::Fails, OldEnd::Finishes, OldEnd::Byes] {
        let wire = Wire::new();
        let old = wire.open();
        let new = wire.open();
        let third = wire.open();
        let spec = switch_spec()
            .open_timeout(Some(secs(5)))
            .stale_after(Some(secs(2)));
        let mut rig = Rig::new(wire.clone(), spec, 64, Knobs::default());
        rig.settle();
        old.data([1]);
        rig.settle();
        rig.link().set_want(2).expect("the link runs");
        rig.settle();
        rig.run(ms(500));
        old.data([2]);
        rig.settle();
        match end {
            OldEnd::Fails => old.fail(Oops(3)),
            OldEnd::Finishes => old.finish(),
            OldEnd::Byes => old.send(Msg::Bye(Retry::Now)),
        }
        rig.settle();
        assert!(old.dropped(), "{end:?}: retired");
        assert!(rig.ends().is_empty(), "{end:?}: no classify");
        assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 1), "{end:?}");
        assert_eq!(wire.connects(), 2, "{end:?}: no other open");
        // Stale at 2 s past the last old item, not before.
        rig.run(ms(1_999));
        assert!(rig.state().is_live(), "{end:?}");
        rig.run(ms(1));
        assert_eq!(rig.state(), st(Phase::Stale, Why::Silent, 0, 1), "{end:?}");
        // The new stream fails: the break path, classified.
        new.fail(Oops(4));
        rig.settle();
        assert_eq!(rig.ends(), ["failed"], "{end:?}");
        assert_eq!(
            rig.state(),
            st(Phase::Reconnecting, Why::Failed, 1, 1),
            "{end:?}"
        );
        assert!(new.dropped());
        assert!(rig.until(secs(3), |rig| rig.wire.connects() == 3));
        third.data([3]);
        rig.settle();
        rig.drain_all();
        assert_eq!(
            rig.states(),
            [
                st(Phase::Live, Why::None, 0, 1),
                st(Phase::Stale, Why::Silent, 0, 1),
                st(Phase::Reconnecting, Why::Failed, 1, 1),
                st(Phase::Live, Why::None, 1, 2),
            ],
            "{end:?}"
        );
        assert_eq!(rig.data(), [(1, Gen(1)), (2, Gen(1)), (3, Gen(2))]);
        assert_ka5(&rig.seen);
    }

    // A new stream that opens after the old one retired: Live{1} to Live{2}.
    let wire = Wire::new();
    let old = wire.open();
    let new = wire.open();
    let mut rig = Rig::new(
        wire,
        switch_spec().open_timeout(Some(secs(5))),
        64,
        Knobs::default(),
    );
    rig.settle();
    old.data([1]);
    rig.settle();
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    old.finish();
    rig.settle();
    assert!(old.dropped());
    new.data([2]);
    rig.settle();
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Live, Why::None, 0, 2)
        ]
    );
    assert_eq!(rig.data(), [(1, Gen(1)), (2, Gen(2))]);
}

/// A rig in a switch: Live{1} on `old` with value 1 delivered, then a want;
/// the new stream is connected and waits for its open item.
fn in_a_switch(knobs: Knobs) -> (Rig, common::Pipe, common::Pipe, common::Pipe) {
    let wire = Wire::new();
    let old = wire.open();
    let new = wire.open();
    let third = wire.open();
    let spec = switch_spec().open_timeout(Some(secs(5)));
    let mut rig = Rig::new(wire, spec, 64, knobs);
    rig.settle();
    old.data([1]);
    rig.settle();
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    assert_eq!(rig.wire.connects(), 2);
    (rig, old, new, third)
}

/// Test 4: each mid-switch case of MT-D1 §3.2 through real I/O, each under
/// the generation rules (KA5 in the inbox; the probe's generation never
/// ahead of the sink's).
#[test]
fn every_mid_switch_case_through_real_io() {
    // An old NewGen raises the generation; the new stream opens at the next.
    let (mut rig, old, new, _) = in_a_switch(Knobs::default());
    old.send(Msg::Epoch(5));
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 2));
    new.data([10]);
    rig.settle();
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Live, Why::None, 0, 2),
            st(Phase::Live, Why::None, 0, 3)
        ]
    );
    assert_eq!(rig.data(), [(1, Gen(1)), (5, Gen(2)), (10, Gen(3))]);
    assert!(old.dropped());
    assert_ka5(&rig.seen);

    // An old stop closes the link and drops the new stream.
    let (mut rig, old, new, _) = in_a_switch(Knobs::default());
    old.send(Msg::Bye(Retry::Stop(4)));
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Closed, Why::Stopped(4), 0, 1));
    assert!(old.dropped() && new.dropped());
    new.data([10]);
    rig.run(secs(10));
    assert_eq!(rig.wire.connects(), 2, "nothing opens");
    rig.drain_all();
    assert_eq!(rig.data(), [(1, Gen(1))]);

    // A kick and a restart do nothing.
    let (mut rig, old, new, _) = in_a_switch(Knobs::default());
    rig.link().kick();
    rig.link().restart();
    rig.settle();
    assert_eq!(rig.wire.connects(), 2);
    assert!(!old.dropped() && !new.dropped());
    old.data([2]);
    rig.settle();
    new.data([10]);
    rig.settle();
    rig.drain_all();
    assert_eq!(rig.data(), [(1, Gen(1)), (2, Gen(1)), (10, Gen(2))]);

    // A wake drops both streams and reconnects once.
    let (mut rig, old, new, third) = in_a_switch(Knobs::default());
    rig.link().woke();
    assert_eq!(rig.state(), st(Phase::Stale, Why::Woke, 0, 1));
    rig.settle();
    assert!(old.dropped() && new.dropped());
    assert_eq!(rig.wire.connects(), 3, "one reconnect, at once");
    third.data([3]);
    rig.settle();
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Reconnecting, Why::Woke, 0, 1),
            st(Phase::Live, Why::None, 0, 2)
        ]
    );
    assert_eq!(rig.data(), [(1, Gen(1)), (3, Gen(2))]);
    assert_ka5(&rig.seen);
}

/// How the new open fails in test 5.
#[derive(Clone, Copy, Debug)]
enum NewFails {
    Refused,
    ConnectTimeout,
    /// A `too_many_streams`-style error item before the open.
    ErrorItem,
    OpenTimeout,
}

/// Test 5: the new open fails. The old stream drops, every item it read is
/// delivered, and the failure's retry applies: `classify` judges it and
/// the link waits its `After(3 s)`. A connect that fails does so with the
/// sink full and an item pending, which is still delivered; a new stream
/// that fails once read needs room in the sink to be read at all.
#[test]
fn a_new_open_that_fails_drops_the_old_stream_and_loses_nothing_read() {
    for fails in [
        NewFails::Refused,
        NewFails::ConnectTimeout,
        NewFails::ErrorItem,
        NewFails::OpenTimeout,
    ] {
        let wire = Wire::new();
        let old = wire.open();
        let new = match fails {
            NewFails::Refused => {
                wire.plan(Plan::Refuse);
                None
            }
            NewFails::ConnectTimeout => {
                wire.plan(Plan::Hang);
                None
            }
            NewFails::ErrorItem | NewFails::OpenTimeout => Some(wire.open()),
        };
        let third = wire.open();
        let knobs = Knobs {
            retry: |_, _| Retry::After(secs(3)),
            ..Knobs::default()
        };
        let spec = switch_spec()
            .open_timeout(Some(secs(5)))
            .connect_timeout(Some(secs(2)));
        // Live{1} and three values fill an inbox of 4; the fourth value
        // is read and waits, the fifth is not read.
        let full = matches!(fails, NewFails::Refused | NewFails::ConnectTimeout);
        let mut rig = Rig::new(wire.clone(), spec, if full { 4 } else { 64 }, knobs);
        rig.settle();
        old.data([1, 2, 3, 4, 5]);
        rig.settle();
        rig.link().set_want(2).expect("the link runs");
        rig.settle();
        let read = if full { 4 } else { 5 };
        assert_eq!(rig.received(), read, "{fails:?}");
        match fails {
            NewFails::ErrorItem => {
                new.as_ref().expect("the new pipe").fail(Oops(8));
                rig.settle();
            }
            NewFails::ConnectTimeout => rig.run(secs(2)),
            NewFails::OpenTimeout => rig.run(secs(5)),
            NewFails::Refused => {}
        }
        let name = match fails {
            NewFails::Refused => "refused",
            NewFails::ConnectTimeout => "timeout-connect",
            NewFails::ErrorItem => "failed",
            NewFails::OpenTimeout => "timeout-open",
        };
        assert_eq!(rig.ends(), [name], "{fails:?}");
        assert!(old.dropped(), "{fails:?}");
        if let Some(new) = &new {
            assert!(new.dropped(), "{fails:?}");
        }
        let why = match fails {
            NewFails::Refused | NewFails::ErrorItem => Why::Failed,
            NewFails::ConnectTimeout | NewFails::OpenTimeout => Why::TimedOut,
        };
        assert_eq!(rig.state(), st(Phase::Reconnecting, why, 1, 1), "{fails:?}");
        // Nothing read is lost: every read value reaches the sink.
        rig.drain_all();
        let values: Vec<_> = (1..=read).map(|v| (v, Gen(1))).collect();
        assert_eq!(rig.data(), values, "{fails:?}");
        // The retry's 3 s wait, then the next open.
        let at = rig.now();
        assert!(rig.until(secs(4), |rig| rig.wire.connects() == 3));
        assert_eq!(rig.now() - at, secs(3), "{fails:?}");
        third.data([9]);
        rig.settle();
        rig.drain_all();
        assert_eq!(rig.data().last(), Some(&(9, Gen(2))), "{fails:?}");
        assert_ka5(&rig.seen);
    }
}

/// Test 6: one switch at a time. Three wants during a switch give one more
/// switch, with the third; with make-before-break off a want drops the
/// stream at once (the break path).
#[test]
fn one_switch_at_a_time() {
    let (mut rig, old, new, third) = in_a_switch(Knobs::default());
    for want in [3, 4, 5] {
        rig.link().set_want(want).expect("the link runs");
        rig.settle();
    }
    assert_eq!(rig.wire.connects(), 2, "a want is held during a switch");
    assert!(!old.dropped());
    new.data([10]);
    rig.settle();
    assert!(old.dropped());
    assert_eq!(rig.wire.connects(), 3, "one more switch");
    assert_eq!(
        rig.wire.requests(),
        [
            Req {
                want: 1,
                attempt: 0
            },
            Req {
                want: 2,
                attempt: 0
            },
            Req {
                want: 5,
                attempt: 0
            }
        ]
    );
    assert!(!new.dropped(), "the switched-to stream is read meanwhile");
    new.data([11]);
    rig.settle();
    third.data([20]);
    rig.settle();
    assert!(new.dropped());
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [1, 2, 3].map(|g| st(Phase::Live, Why::None, 0, g))
    );
    assert_eq!(
        rig.data(),
        [(1, Gen(1)), (10, Gen(2)), (11, Gen(2)), (20, Gen(3))]
    );

    // Off: the break path.
    let wire = Wire::new();
    let old = wire.open();
    let mut rig = Rig::new(
        wire,
        switch_spec().make_before_break(false),
        64,
        Knobs::default(),
    );
    rig.settle();
    old.data([1]);
    rig.settle();
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    assert!(old.dropped());
    assert_eq!(rig.state(), st(Phase::Reconnecting, Why::Want, 0, 1));
}

/// Test 6, the attempt: a switch after a healthy run requests attempt 0,
/// and its Live carries it, while the Live before kept the outage's.
#[test]
fn a_switch_after_a_healthy_run_requests_attempt_0() {
    let wire = Wire::new();
    wire.plan(Plan::Refuse);
    let old = wire.open();
    let new = wire.open();
    let mut rig = Rig::new(wire, switch_spec(), 64, Knobs::default());
    rig.settle();
    assert!(rig.until(secs(5), |rig| rig.wire.connects() == 2));
    old.data([1]);
    rig.settle();
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 1, 1));
    rig.run(secs(61));
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    new.data([2]);
    rig.settle();
    assert_eq!(
        rig.wire.requests().last(),
        Some(&Req {
            want: 2,
            attempt: 0
        })
    );
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 2));
}

/// Test 6, the read order: the new stream is read before the old one, so
/// an always-ready old stream, which spends every poll's 32 items, never
/// holds the switch back: the new stream's open item is read in the poll
/// after the want, with at most a poll's worth of old items before it.
/// The open is an item (an open timeout is set): opened at the connect,
/// the switch would not wait for a read at all.
#[test]
fn an_always_ready_old_stream_never_holds_the_switch_back() {
    let wire = Wire::new();
    let old = Pipe::endless();
    wire.plan(Plan::Open(old.clone()));
    let new = wire.open();
    let knobs = Knobs {
        push_data: false,
        ..Knobs::default()
    };
    let spec = switch_spec().open_timeout(Some(secs(5)));
    let mut rig = Rig::new(wire, spec, 64, knobs);
    let probe = rig.link().probe().clone();
    let mut polls = 0;
    let mut poll_until = |rig: &Rig, done: &dyn Fn() -> bool| {
        rig.rt.block_on(poll_fn(|cx| {
            polls += 1;
            if done() || polls > 1_000 {
                return Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        }));
    };
    poll_until(&rig, &|| probe.received() >= 100);
    rig.link().set_want(2).expect("the link runs");
    new.data([1000]);
    let before = probe.received();
    poll_until(&rig, &|| probe.state().generation() == Gen(2));
    assert_eq!(probe.state().generation(), Gen(2), "the switch happened");
    let read = probe.received() - before;
    assert!(read <= 2 * 32, "{read} items read before the switch");
    assert!(old.dropped());
}

/// Test 6, the share: while the old stream is held, the new one reads at
/// most half of what is left of each poll's 32 items, so a new stream with
/// many items before its open (3,200 heartbeats) never holds the old one
/// back: the old stream's values are read within the first poll's items.
/// Without the share they wait behind all 3,200.
#[test]
fn a_new_stream_with_items_before_its_open_never_holds_the_old_one_back() {
    let (mut rig, old, new, _) = in_a_switch(Knobs::default());
    for _ in 0..3_200 {
        new.send(Msg::Beat);
    }
    old.data([2, 3, 4]);
    let n0 = rig.received();
    let mut settles = 0;
    while new.unread() > 0 && settles < 1_000 {
        rig.settle();
        settles += 1;
    }
    assert_eq!(new.unread(), 0, "every heartbeat read");
    new.data([10]);
    rig.settle();
    rig.drain_all();
    let places: Vec<u64> = rig
        .seen
        .iter()
        .filter_map(|ev| match ev {
            Ev::Data { v: 2..=4, n, .. } => Some(n - n0),
            _ => None,
        })
        .collect();
    assert_eq!(places.len(), 3, "{places:?}");
    assert!(
        places.iter().all(|&at| at <= 32),
        "the old values' places among the items read after the want: {places:?}"
    );
    assert_eq!(rig.received() - n0, 3_204, "every item read");
    assert_eq!(
        rig.data(),
        [
            (1, Gen(1)),
            (2, Gen(1)),
            (3, Gen(1)),
            (4, Gen(1)),
            (10, Gen(2))
        ]
    );
    assert!(old.dropped());
    assert_ka5(&rig.seen);
}

/// The probe during a switch (`delivered()`'s match): a Live the sink
/// refused, then a want whose connect hangs, then the drain. The sink
/// takes Live{1} while the old stream is read; the probe reads it too.
#[test]
fn a_live_taken_during_a_switch_is_the_probes() {
    let wire = Wire::new();
    let old = wire.open();
    wire.plan(Plan::Hang);
    let mut rig = Rig::new(wire, switch_spec(), 4, Knobs::default());
    rig.fill();
    rig.settle();
    assert_eq!(rig.state().phase(), Phase::Connecting, "Live{{1}} waits");
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    assert_eq!(rig.wire.connects(), 2, "the switch's connect");
    assert!(!old.dropped());
    rig.drain_all();
    assert_eq!(rig.states(), [st(Phase::Live, Why::None, 0, 1)]);
    old.data([7]);
    rig.settle();
    rig.drain_all();
    assert_eq!(rig.data(), [(7, Gen(1))]);
    assert_eq!(
        rig.state(),
        st(Phase::Live, Why::None, 0, 1),
        "the probe reads the Live the sink took"
    );
}

/// An old `NewGen` whose Live the sink refused, then a want whose new
/// stream opens at the connect (no open timeout) while that Live and the
/// epoch's item wait: the sink takes Live{2}, the epoch's item, Live{3}
/// and the new stream's item, nothing of the old stream after Live{3};
/// the probe ends at Live{3}.
#[test]
fn a_switch_at_the_connect_waits_behind_an_old_new_generation() {
    let wire = Wire::new();
    let old = wire.open();
    let new = wire.open();
    let mut rig = Rig::new(wire, switch_spec(), 4, Knobs::default());
    rig.settle();
    old.data([1]);
    rig.settle();
    rig.fill();
    old.send(Msg::Epoch(5));
    rig.settle();
    assert_eq!(rig.received(), 2);
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    assert!(
        old.dropped(),
        "the switch at the connect drops the old stream"
    );
    new.data([10]);
    old.data([6]);
    rig.settle();
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [1, 2, 3].map(|g| st(Phase::Live, Why::None, 0, g))
    );
    assert_eq!(rig.data(), [(1, Gen(1)), (5, Gen(2)), (10, Gen(3))]);
    assert_ka5(&rig.seen);
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 3));
}

/// Once the old stream retired, an end the protocol gives is the new
/// open's: a Stale the sink answers with a stop closes the link and drops
/// the new stream. Mapped to the old stream, the stop would be lost and
/// the new stream kept.
#[test]
fn an_end_given_after_the_old_stream_retired_is_the_new_opens() {
    let wire = Wire::new();
    let old = wire.open();
    let new = wire.open();
    let knobs = Knobs {
        stop_at_stale: true,
        ..Knobs::default()
    };
    let spec = switch_spec()
        .open_timeout(Some(secs(5)))
        .stale_after(Some(secs(2)));
    let mut rig = Rig::new(wire.clone(), spec, 64, knobs);
    rig.settle();
    old.data([1]);
    rig.settle();
    rig.link().set_want(2).expect("the link runs");
    rig.settle();
    old.finish();
    rig.settle();
    assert!(old.dropped(), "retired");
    assert_eq!(rig.state(), st(Phase::Live, Why::None, 0, 1));
    assert!(rig.until(secs(3), |rig| rig.state().phase() != Phase::Live));
    assert_eq!(rig.state(), st(Phase::Closed, Why::Stopped(9), 0, 1));
    assert!(new.dropped(), "the stop drops the new stream");
    rig.run(secs(10));
    assert_eq!(wire.connects(), 2, "nothing opens");
    rig.drain_all();
    assert_eq!(
        rig.states(),
        [
            st(Phase::Live, Why::None, 0, 1),
            st(Phase::Stale, Why::Silent, 0, 1),
            st(Phase::Closed, Why::Stopped(9), 0, 1)
        ]
    );
}

/// Test 9 (G4, D6), KUI's part. `Probe::received` is monotone across a
/// reconnect and a `NewGen`, and equals `Rx::n` of a pending item. A side
/// producer on the ordered inbox and the link each keep their own order.
#[test]
fn received_is_monotone_and_two_producers_keep_their_own_order() {
    let wire = Wire::new();
    let first = wire.open();
    let second = wire.open();
    let knobs = Knobs {
        retry: |_, _| Retry::Now,
        ..Knobs::default()
    };
    let mut rig = Rig::new(wire, switch_spec(), 4, knobs);
    let mut seen = vec![rig.received()];
    let mut side = 0_u64;
    let mut step = |rig: &mut Rig, seen: &mut Vec<u64>| {
        rig.settle();
        seen.push(rig.received());
        // The side producer: its own sequence, stamped with the probe.
        side += 1;
        let generation = rig.state().generation();
        let _ = rig.side.try_push(Ev::Data {
            v: 1_000 + side,
            generation,
            n: rig.received(),
        });
        rig.drain_all();
    };
    step(&mut rig, &mut seen);
    first.data([1, 2]);
    step(&mut rig, &mut seen);
    first.send(Msg::Epoch(3));
    step(&mut rig, &mut seen);
    // A full inbox: the next item read waits, and `received` names it.
    rig.fill();
    first.data([4]);
    rig.settle();
    let pending = rig.received();
    seen.push(pending);
    // Then a reconnect.
    first.fail(Oops(1));
    step(&mut rig, &mut seen);
    let n_of_4 = rig
        .seen
        .iter()
        .find_map(|ev| match ev {
            Ev::Data { v: 4, n, .. } => Some(*n),
            _ => None,
        })
        .expect("the pending item, delivered");
    assert_eq!(pending, n_of_4, "received() is the pending item's n");
    second.data([5, 6]);
    step(&mut rig, &mut seen);
    rig.drain_all();
    assert!(
        seen.windows(2).all(|w| w[0] <= w[1]),
        "received() never falls: {seen:?}"
    );
    assert_eq!(rig.received(), 6);
    // Each producer's own order.
    let link: Vec<u64> = rig
        .seen
        .iter()
        .filter_map(|ev| match ev {
            Ev::Data { v, n, .. } if *v < 1_000 => Some(*n),
            _ => None,
        })
        .collect();
    let sides: Vec<u64> = rig
        .seen
        .iter()
        .filter_map(|ev| match ev {
            Ev::Data { v, .. } if *v > 1_000 => Some(*v),
            _ => None,
        })
        .collect();
    assert!(link.windows(2).all(|w| w[0] < w[1]), "{link:?}");
    assert!(sides.windows(2).all(|w| w[0] < w[1]), "{sides:?}");
    assert!(
        sides.len() >= 4,
        "control: the side producer pushed: {sides:?}"
    );
}

/// An order's record: its cumulative filled quantity (the protocol's own
/// version) and the `n` it is stamped with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fill {
    filled: u32,
    n: u64,
}

/// The reference merge (D6): the record with the greater
/// `(filled, n)` wins.
fn by_version(a: Fill, b: Fill) -> Fill {
    if (b.filled, b.n) > (a.filled, a.n) {
        b
    } else {
        a
    }
}

/// The rejected merge: a side read stamped at its return wins on a later
/// or equal `n`.
fn stamped_at_return(stream: Fill, read: Fill) -> Fill {
    if read.n >= stream.n { read } else { stream }
}

/// Test 9's merge: a side read (a REST snapshot of an order) is stamped
/// with `received()` taken before its request; a fill the stream delivers
/// during the request (`n` above the stamp) beats it under the reference
/// merge. The control: stamped at its return, the read wins and shows the
/// older fill.
#[test]
fn a_fill_read_during_a_side_request_wins_the_reference_merge() {
    let wire = Wire::new();
    let first = wire.open();
    let mut rig = Rig::new(wire, switch_spec(), 64, Knobs::default());
    rig.settle();
    first.data([1]);
    rig.settle();
    // The side request is sent: the stamp before it.
    let stamp = rig.received();
    // While it is in flight the stream delivers a fill of 5.
    first.data([5]);
    rig.settle();
    rig.drain_all();
    let n = rig
        .seen
        .iter()
        .find_map(|ev| match ev {
            Ev::Data { v: 5, n, .. } => Some(*n),
            _ => None,
        })
        .expect("the fill");
    assert!(n > stamp, "the fill is read after the stamp");
    let stream = Fill { filled: 5, n };
    // The read returns the order as the server saw it before that fill.
    let read = Fill {
        filled: 3,
        n: stamp,
    };
    assert_eq!(by_version(stream, read), stream);
    assert_eq!(by_version(read, stream), stream);
    // The control: stamped at its return (after the fill was read).
    let at_return = Fill {
        filled: 3,
        n: rig.received(),
    };
    assert_eq!(
        stamped_at_return(stream, at_return),
        at_return,
        "control: the stamp at return shows the older fill"
    );
}
