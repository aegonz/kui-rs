//! MT-2 test 14 (MT-D1 §3.3, §6): the link allocates nothing per item.
//! 10,000 items of plain values through a protocol that delivers them
//! nowhere: no allocation and no free on the supervisor's thread after
//! warm-up. And the B3 steady frame (k-design R8) with a live link in the
//! window's state: still none on the UI thread. Counted by `kui-counters`'
//! allocator for the measuring thread only.
//!
//! The control: one `Box::new(0_u8)` planted in the protocol's `received`
//! for one item counts exactly one allocation and one free.

mod common;

use std::future::poll_fn;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use common::{Ev, Feed, Knobs, Rig, Wire, spec};
use kui_app::testing::{Env, Harness};
use kui_core::inbox::{Inbox, Never};
use kui_core::phase::Config;
use kui_counters::alloc::{Counting, Snapshot};
use kui_tokio::Scope;
use kui_tokio::link::{Link, Probe, State};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Allocations and frees `f` makes on this thread.
fn counted(f: impl FnOnce()) -> (u64, u64) {
    let before = Snapshot::now();
    f();
    let counts = Snapshot::now().since(before);
    (counts.allocs(), counts.deallocs())
}

/// Runs `rig`'s runtime on this thread until the link has read `n` items.
fn read_until(rig: &Rig, probe: &Probe, n: u64) {
    rig.rt.block_on(poll_fn(|cx| {
        if probe.received() >= n {
            return Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }));
}

/// The counts of items 1,001 to 11,000 on an always-ready stream, with
/// `plant` boxing once in `received`.
fn ten_thousand_items(plant: Option<u64>) -> (u64, u64) {
    let knobs = Knobs {
        push_data: false,
        plant,
        ..Knobs::default()
    };
    let rig = Rig::new(Wire::endless(), spec(), 64, knobs);
    let probe = rig.link.as_ref().expect("the link").probe().clone();
    read_until(&rig, &probe, 1_000);
    counted(|| read_until(&rig, &probe, 11_000))
}

#[test]
fn ten_thousand_items_allocate_and_free_nothing() {
    assert_eq!(ten_thousand_items(None), (0, 0));
}

#[test]
fn control_a_box_planted_for_one_item_counts_once() {
    assert_eq!(ten_thousand_items(Some(5_000)), (1, 1));
}

/// The link held as a window's state holds it, its inbox owned by that
/// state.
struct Owner {
    _link: Link<u64>,
    events: u64,
}

/// B3 with a live link: 1,000 steady frames with the link Live on a
/// worker (its stream parked), its `Latest` and its inbox in the window,
/// allocate and free nothing on the UI thread and do no work.
#[test]
fn steady_frames_with_a_live_link_allocate_and_free_nothing() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    let scope = Scope::new(runtime.handle());
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let (inbox, tx) = Inbox::new(harness.core().changes(), 8, Never);
    let (_latest, latest_tx) = harness.latest(State::START);
    let wire = Wire::new();
    let pipe = wire.open();
    let feed = Feed::new(tx, Knobs::default(), Arc::default());
    let link = Link::open(&scope, wire, feed, 1, spec().publish(latest_tx)).expect("an open scope");
    let probe = link.probe().clone();
    let owner = harness.edit(|lease| {
        let st = lease.insert_state(|_| Owner {
            _link: link,
            events: 0,
        });
        lease.own_inbox(inbox, st, |owner: &mut Owner, _, _: &mut Ev| {
            owner.events += 1;
        });
        st
    });
    pipe.data([1, 2]);
    while probe.received() < 2 || !probe.state().is_live() {
        std::thread::sleep(Duration::from_millis(1));
    }
    harness.steps(20);
    let events = harness.edit(|lease| lease.state(owner).map(|owner| owner.events));
    assert_eq!(events, Some(3), "the Live and two items reached the state");
    harness.assert_idle(0);
    let mut total = Snapshot::default();
    for frame in 0..1_000 {
        let step = harness.step();
        assert!(
            step.builds == 0 && step.frames == 0 && step.visits.ingests() == 0,
            "frame {frame} did work: {step:?}"
        );
        total.add(step.allocs);
    }
    assert_eq!(
        (total.allocs(), total.deallocs()),
        (0, 0),
        "1,000 steady frames with a live link allocated or freed on the UI thread"
    );
    assert!(probe.state().is_live());
}
