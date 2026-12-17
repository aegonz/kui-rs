//! B3 (k-design R1, R8): a steady frame with no send and no result
//! allocates nothing and frees nothing on the UI thread, with a live scope
//! and its tasks parked on a queue, a newest slot, an inbox and a call's
//! request slot, beside the call's `Remote` cell; and the UI's
//! sends, once payloads have their working size, allocate and free nothing;
//! nor do 1,000 calls of plain data, their starts and the frames that apply
//! their pooled replies, nor 1,000 calls whose values are heap strings (each
//! value it replaces goes back to the worker in the pooled reply); a start
//! after a heap failure frees it once, its stated cost (K1r). With the
//! sends and starts inside a frame's scope (F-497), holding the wake and
//! making it at the scope's end allocate and free nothing either, nor does
//! a scope that fills all 32 hold slots and overflows (bar 3, A11).
//! MT-5: 1,000 rounds of three keyed calls in flight at once, their heap
//! values re-armed per key, allocate and free nothing on the UI thread
//! either, with their wakes held. F-623: `table()` allocates nothing for
//! the server's owed answers on the UI thread; the serve reserves one a row
//! on its worker, so the poll that takes a cancel of every row at once
//! allocates nothing there either.
//! Counted by `kui-counters`' allocator for the measuring thread (other
//! threads do not reach its counts), allocations and frees both.
//!
//! The controls: a planted `Box` is counted, its free too; a `try_send` by
//! value frees the payload it displaces, which shows as one free.
//!
//! Each wait polls for up to a minute of the test's own counted time
//! (`timing`): a stop of the test run (a timing check's freeze) counts
//! little of it (F-996).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::inbox::{Inbox, Never};
use kui_core::phase::{Config, Untracked};
use kui_counters::alloc::{Counting, Snapshot};
use kui_tokio::calls::{Calls, Rows};
use kui_tokio::latest_table::LatestTable;
use kui_tokio::outbox::{self, Rejected};
use kui_tokio::{Call, Failure, Remote, Scope, Sender, Serve};

mod timing;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Allocations and frees `f` makes on this thread.
fn counted(f: impl FnOnce()) -> (u64, u64) {
    let before = Snapshot::now();
    f();
    let counts = Snapshot::now().since(before);
    (counts.allocs(), counts.deallocs())
}

#[test]
fn control_the_counter_counts_a_planted_box_and_its_free() {
    assert_eq!(
        counted(|| drop(std::hint::black_box(Box::new(7_u64)))),
        (1, 1)
    );
}

kui_core::state! {
    /// The state that owns the work: its scope and the UI's ends.
    struct Work {
        fed: Local<u64>,
        quote: Local<Remote<u64, ()>>,
        scope: Untracked<Scope>,
        orders: Untracked<outbox::Queue<u64>>,
        wants: Untracked<outbox::Newest<u64>>,
        call: Untracked<Call<u64, u64, ()>>,
    }
}

/// 1,000 steady frames with a live scope whose four tasks are parked (a
/// queue's consumer, a newest slot's reader, a feed holding a window inbox,
/// a call's server), beside the call's `Remote` cell and its reply inbox:
/// no allocation and no free on the UI thread, no ingest, no build.
#[test]
fn steady_frames_with_parked_tasks_allocate_and_free_nothing() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let (inbox, tx) = Inbox::new(harness.core().changes(), 8, Never);
    let (parked_tx, parked) = mpsc::channel();
    harness.edit(|lease| {
        let mut scope = Scope::new(runtime.handle());
        let (orders, mut orders_rx) = outbox::queue::<u64>(8);
        let (wants, mut wants_rx) = outbox::newest::<u64>(0);
        let (call, replies, server) = kui_tokio::call(lease.changes());
        let feed = Sender::new(tx);
        let parked_a = parked_tx.clone();
        scope
            .spawn(move |_| async move {
                let _ = parked_a.send(());
                while orders_rx.recv().await.is_some() {}
            })
            .expect("an open scope");
        let parked_b = parked_tx.clone();
        scope
            .spawn(move |_| async move {
                let _ = parked_b.send(());
                while wants_rx.changed().await.is_some() {}
            })
            .expect("an open scope");
        let parked_c = parked_tx.clone();
        scope
            .spawn(move |cancel| async move {
                let _ = parked_c.send(());
                server
                    .serve(cancel, Serve::default(), |n: u64| async move { Ok(n) })
                    .await;
            })
            .expect("an open scope");
        scope
            .spawn(move |cancel| async move {
                let _feed = feed;
                let _ = parked_tx.send(());
                cancel.cancelled().await;
            })
            .expect("an open scope");
        let st = lease.insert_state(|cx| Work {
            fed: cx.local(0),
            quote: cx.local(Remote::Idle),
            scope: Untracked::new(scope),
            orders: Untracked::new(orders),
            wants: Untracked::new(wants),
            call: Untracked::new(call),
        });
        lease.own_inbox(inbox, st, |work: &mut Work, marks, event: &mut u64| {
            work.fed.set(marks, *event);
        });
        lease.own_inbox(replies, st, |work: &mut Work, marks, reply| {
            reply.apply(&mut work.quote, marks);
        });
    });
    for _ in 0..4 {
        timing::recv(&parked).expect("a task started");
    }
    std::thread::sleep(Duration::from_millis(20));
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
        "1,000 steady frames allocated or freed on the UI thread"
    );
}

/// The UI's queue sends, in place, after warm-up: 10,000 `try_send_with`
/// into a queue a task drains with `recv_with`, which leaves each payload
/// in its slot. No allocation and no free on the UI thread, whether a send
/// lands, wakes the parked consumer, or is refused as `Full`.
#[test]
fn ten_thousand_queue_sends_in_place_allocate_and_free_nothing() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    let (mut tx, mut rx) = outbox::queue::<Vec<u8>>(8);
    let consumer = runtime.spawn(async move {
        let mut bytes = 0;
        while let Some(len) = rx.recv_with(|payload| payload.len()).await {
            bytes += len;
        }
        bytes
    });
    let fill = |round: u32| {
        move |payload: &mut Vec<u8>| {
            payload.clear();
            payload.extend(round.to_le_bytes().iter().cycle().take(64));
        }
    };
    // Warm-up: each of the ring's payloads, and the spare, reach 64 bytes.
    for round in 0..64 {
        while tx.try_send_with(fill(round)) == Err(Rejected::Full(())) {
            std::thread::yield_now();
        }
    }
    // Every send lands: a refused one yields and goes again, so the
    // counted region holds landed sends, wakes of the parked consumer and
    // refusals however the worker is scheduled.
    let mut refused = 0;
    let (allocs, frees) = counted(|| {
        for round in 0..10_000 {
            while tx.try_send_with(fill(round)) == Err(Rejected::Full(())) {
                refused += 1;
                std::thread::yield_now();
            }
        }
    });
    assert_eq!(
        (allocs, frees),
        (0, 0),
        "10,000 sends, {refused} refusals on the way"
    );
    drop(tx);
    let bytes = runtime.block_on(consumer).expect("the consumer ended");
    assert_eq!(bytes, (64 + 10_000) * 64);
}

/// The same sends, each inside a frame's scope (F-497): a send that finds
/// the consumer parked holds its wake, and the scope's end makes it. The
/// hold, the scope and the wake allocate and free nothing, and some wakes
/// were held (counted, so the row cannot pass without holding any).
#[test]
fn ten_thousand_queue_sends_with_held_wakes_allocate_and_free_nothing() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    let (mut tx, mut rx) = outbox::queue::<Vec<u8>>(8);
    let consumer = runtime.spawn(async move {
        let mut bytes = 0;
        while let Some(len) = rx.recv_with(|payload| payload.len()).await {
            bytes += len;
        }
        bytes
    });
    let fill = |round: u32| {
        move |payload: &mut Vec<u8>| {
            payload.clear();
            payload.extend(round.to_le_bytes().iter().cycle().take(64));
        }
    };
    // A lost wake leaves the queue full: fail, rather than spin forever.
    let send = |tx: &mut outbox::Queue<Vec<u8>>, round: u32| {
        let frame = kui_types::wake_defer::scope();
        let mut running = timing::Running::new();
        while tx.try_send_with(fill(round)) == Err(Rejected::Full(())) {
            assert!(
                running.poll() < timing::MUST_COME,
                "the consumer took nothing for a counted minute: a held wake was lost"
            );
            std::thread::yield_now();
        }
        drop(frame);
    };
    for round in 0..64 {
        send(&mut tx, round);
    }
    let deferred = kui_types::wake_defer::counts().deferred;
    let (allocs, frees) = counted(|| {
        for round in 0..10_000 {
            send(&mut tx, round);
            if round % 16 == 0 {
                // Let the consumer drain and park, so sends find it parked.
                std::thread::sleep(Duration::from_micros(200));
            }
        }
    });
    assert_eq!((allocs, frees), (0, 0), "10,000 sends with held wakes");
    let counts = kui_types::wake_defer::counts();
    assert!(counts.deferred > deferred, "no send's wake was held");
    assert_eq!((counts.held, counts.overflowed), (0, 0));
    drop(tx);
    let bytes = runtime.block_on(consumer).expect("the consumer ended");
    assert_eq!(bytes, (64 + 10_000) * 64);
}

/// A frame whose scope fills all of the thread's hold slots and overflows
/// (bar 3, A11): 33 sends inside one scope, each to its own parked
/// consumer, so 32 are held and the 33rd wakes at once; the scope's end
/// wakes the 32. The holds, the overflow's wake and the 32 wakes allocate
/// and free nothing. Rounds whose consumers were all parked are counted and
/// printed, and the row passes only when most of its frames filled the
/// slots.
#[test]
fn a_scope_that_fills_every_hold_slot_and_overflows_allocates_and_frees_nothing() {
    const QUEUES: usize = kui_types::wake_defer::CAPACITY + 1;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime");
    let taken = Arc::new(AtomicU64::new(0));
    // Each consumer's flag: set when its receive found its queue empty and
    // left its waker (it parked), cleared when it takes. The flag is
    // cleared before `taken` moves, so a test that sees every send taken
    // and every flag set knows each consumer parked after its take.
    let waiting: Arc<Vec<AtomicBool>> =
        Arc::new((0..QUEUES).map(|_| AtomicBool::new(false)).collect());
    let mut txs: Vec<_> = (0..QUEUES)
        .map(|i| {
            let (tx, mut rx) = outbox::queue::<u64>(8);
            let (taken, waiting) = (Arc::clone(&taken), Arc::clone(&waiting));
            runtime.spawn(async move {
                // `recv`, saying when it parks.
                while std::future::poll_fn(|cx| {
                    let got = rx.poll_recv(cx);
                    waiting[i].store(got.is_pending(), Ordering::Release);
                    got
                })
                .await
                .is_some()
                {
                    taken.fetch_add(1, Ordering::Release);
                }
            });
            tx
        })
        .collect();
    // Every consumer has taken what was sent and parked again: a lost wake
    // fails. An ordering, not a sleep: a consumer still awake at the next
    // frame's send would need no wake, and its slot would not fill.
    let parked = |sent: u64| {
        let mut running = timing::Running::new();
        while taken.load(Ordering::Acquire) < sent
            || !waiting.iter().all(|parked| parked.load(Ordering::Acquire))
        {
            assert!(
                running.poll() < timing::MUST_COME,
                "a consumer was never woken, or never parked"
            );
            std::thread::yield_now();
        }
    };
    // One frame: a send to every queue inside one scope. Returns the
    // wakers held before the scope's end and the wakes that overflowed.
    let frame = |txs: &mut [outbox::Queue<u64>], sent: &mut u64| {
        let overflowed = kui_types::wake_defer::counts().overflowed;
        let scope = kui_types::wake_defer::scope();
        for tx in txs.iter_mut() {
            assert!(tx.try_send(*sent).is_ok(), "a queue had room");
            *sent += 1;
        }
        let counts = kui_types::wake_defer::counts();
        drop(scope);
        (counts.held, counts.overflowed - overflowed)
    };
    let mut sent = 0;
    for _ in 0..4 {
        parked(sent);
        frame(&mut txs, &mut sent);
    }
    const FRAMES: u64 = 50;
    let mut full = 0;
    let (allocs, frees) = counted(|| {
        for _ in 0..FRAMES {
            parked(sent);
            let (held, overflowed) = frame(&mut txs, &mut sent);
            full += u64::from(held == kui_types::wake_defer::CAPACITY && overflowed == 1);
        }
        parked(sent);
    });
    println!("A11: {full} of {FRAMES} frames filled all 32 slots and overflowed");
    assert_eq!((allocs, frees), (0, 0), "50 frames that fill every slot");
    // A majority, not one: the zero counts must speak for frames that
    // filled the slots, not for a row that mostly found consumers awake.
    assert!(
        full * 2 > FRAMES,
        "{full} of {FRAMES} frames filled all 32 slots and overflowed: not a majority"
    );
    assert_eq!(kui_types::wake_defer::counts().held, 0);
    drop(txs);
}

/// The UI's newest sets, in place, after warm-up: 10,000 `set_with` and
/// reads, no allocation and no free.
#[test]
fn ten_thousand_newest_sets_in_place_allocate_and_free_nothing() {
    let (mut tx, mut rx) = outbox::newest::<Vec<u8>>(Vec::new());
    let mut cx = Context::from_waker(Waker::noop());
    let mut round =
        |tx: &mut outbox::Newest<Vec<u8>>, rx: &mut outbox::NewestRx<Vec<u8>>, n: u8| {
            tx.set_with(|v| {
                v.clear();
                v.extend(std::iter::repeat_n(n, 64));
            })
            .expect("the reader is open");
            let Poll::Ready(Some(v)) = rx.poll_changed(&mut cx) else {
                panic!("nothing fresh");
            };
            assert_eq!(v.len(), 64);
        };
    for n in 0..8 {
        round(&mut tx, &mut rx, n);
    }
    let (allocs, frees) = counted(|| {
        for n in 0..10_000_u32 {
            round(&mut tx, &mut rx, n as u8);
        }
    });
    assert_eq!((allocs, frees), (0, 0));
}

/// The control for the frees: `try_send` by value drops the spare it
/// replaces, a payload a send got back from its slot, and the counter sees
/// that one free.
#[test]
fn control_a_send_by_value_frees_the_payload_it_displaces() {
    let (mut tx, mut rx) = outbox::queue::<String>(2);
    let mut cx = Context::from_waker(Waker::noop());
    let mut lap = |tx: &mut outbox::Queue<String>, item: String| {
        tx.try_send(item).expect("a free slot");
        assert!(matches!(
            rx.poll_recv_with(&mut cx, |s| s.len()),
            Poll::Ready(Some(_))
        ));
    };
    for name in ["a", "b", "c"] {
        lap(&mut tx, name.repeat(8));
    }
    let item = "d".repeat(8);
    let (allocs, frees) = counted(|| lap(&mut tx, item));
    assert_eq!((allocs, frees), (0, 1), "the displaced spare's free");
}

kui_core::state! {
    /// A quote a call fetches: plain data each way.
    struct Quote {
        price: Local<Remote<u64, ()>>,
        call: Untracked<Call<u64, u64, ()>>,
        scope: Untracked<Scope>,
    }
}

/// The reply path, pooled (k-design §6 B3, R3): after warm-up, 1,000 calls
/// of plain data, each started in place (`start_with`, a wake of the parked
/// server) and answered through the one-reply inbox, allocate and free
/// nothing on the UI thread, the frames that apply the replies included.
#[test]
fn a_thousand_calls_after_warm_up_allocate_and_free_nothing() {
    let (allocs, frees, _) = plain_calls(false);
    assert_eq!(
        (allocs, frees),
        (0, 0),
        "1,000 calls allocated or freed on the UI thread"
    );
}

/// The same 1,000 calls, each started inside a frame's scope (F-497), so
/// the server's wake is held and made when the scope ends: the hold, the
/// scope and its wake allocate and free nothing either. Most starts find
/// the server parked, so their wakes are held (counted, so the row cannot
/// pass without holding any).
#[test]
fn a_thousand_calls_with_held_wakes_allocate_and_free_nothing() {
    let (allocs, frees, held) = plain_calls(true);
    assert_eq!(
        (allocs, frees),
        (0, 0),
        "1,000 calls with held wakes allocated or freed on the UI thread"
    );
    assert!(held > 0, "no start's wake was held");
}

/// 1,000 plain-data calls after 64 warm-up calls, each start inside a
/// scope when `held` (a frame's, standing in): the allocations and frees
/// on the UI thread, and the starts whose wakes were held.
fn plain_calls(held: bool) -> (u64, u64, u64) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let st = harness.edit(|lease| {
        let (call, replies, server) = kui_tokio::call(lease.changes());
        let mut scope = Scope::new(runtime.handle());
        scope
            .spawn(move |cancel| {
                server.serve(cancel, Serve::default(), |n: u64| async move { Ok(n * 2) })
            })
            .expect("an open scope");
        let st = lease.insert_state(|cx| Quote {
            price: cx.local(Remote::Idle),
            call: Untracked::new(call),
            scope: Untracked::new(scope),
        });
        lease.own_inbox(replies, st, |s: &mut Quote, marks, reply| {
            reply.apply(&mut s.price, marks);
        });
        st
    });
    let settled = |harness: &mut Harness, n: u64| {
        let lease = harness.core_mut().lease();
        lease
            .state(st)
            .expect("the state")
            .price
            .get(&lease)
            .value()
            == Some(&(n * 2))
    };
    // One call: its start and the steps until its reply is applied.
    let call = |harness: &mut Harness, n: u64| {
        let before = Snapshot::now();
        let frame = held.then(kui_types::wake_defer::scope);
        harness.edit(|lease| {
            lease.update(st, |s, marks| {
                s.call
                    .get_mut()
                    .start_with(&mut s.price, marks, |req| *req = n)
                    .expect("the server is up");
            });
        });
        drop(frame);
        let mut counts = Snapshot::now().since(before);
        let mut running = timing::Running::new();
        while !settled(harness, n) {
            assert!(running.poll() < timing::MUST_COME, "call {n} never settled");
            counts.add(harness.step().allocs);
            std::thread::yield_now();
        }
        counts
    };
    for n in 1..=64 {
        call(&mut harness, n);
    }
    let deferred = kui_types::wake_defer::counts().deferred;
    let mut total = Snapshot::default();
    for n in 65..65 + 1_000 {
        total.add(call(&mut harness, n));
    }
    let deferred = kui_types::wake_defer::counts().deferred - deferred;
    (total.allocs(), total.deallocs(), deferred)
}

kui_core::state! {
    /// A quote whose value and error are heap strings.
    struct Text {
        text: Local<Remote<String, String>>,
        call: Untracked<Call<u64, String, String>>,
        scope: Untracked<Scope>,
    }
}

/// 1,000 calls after 64 warm-up calls, whose server answers each `n` with a
/// heap string, failing every `fail_every`-th (0: never): the allocations
/// and frees on the UI thread, the starts and every frame until each reply
/// is applied, and the remote the last call left.
fn heap_calls(fail_every: u64) -> ((u64, u64), Remote<String, String>) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let st = harness.edit(|lease| {
        let (call, replies, server) = kui_tokio::call(lease.changes());
        let mut scope = Scope::new(runtime.handle());
        scope
            .spawn(move |cancel| {
                server.serve(cancel, Serve::default(), move |n: u64| async move {
                    let text = format!("{n}: a payload well past any inline size");
                    if fail_every != 0 && n.is_multiple_of(fail_every) {
                        Err(text)
                    } else {
                        Ok(text)
                    }
                })
            })
            .expect("an open scope");
        let st = lease.insert_state(|cx| Text {
            text: cx.local(Remote::Idle),
            call: Untracked::new(call),
            scope: Untracked::new(scope),
        });
        lease.own_inbox(replies, st, |s: &mut Text, marks, reply| {
            reply.apply(&mut s.text, marks);
        });
        st
    });
    let remote = |harness: &mut Harness| {
        let lease = harness.core_mut().lease();
        lease.state(st).expect("the state").text.get(&lease).clone()
    };
    let call = |harness: &mut Harness, n: u64| {
        let before = Snapshot::now();
        harness.edit(|lease| {
            lease.update(st, |s, marks| {
                s.call
                    .get_mut()
                    .start_with(&mut s.text, marks, |req| *req = n)
                    .expect("the server is up");
            });
        });
        let mut counts = Snapshot::now().since(before);
        let mut running = timing::Running::new();
        // The probe's clone is outside the counted regions.
        while remote(harness).is_pending() {
            assert!(running.poll() < timing::MUST_COME, "call {n} never settled");
            counts.add(harness.step().allocs);
            std::thread::yield_now();
        }
        counts
    };
    for n in 1..=64 {
        call(&mut harness, n);
    }
    let mut total = Snapshot::default();
    for n in 65..65 + 1_000 {
        total.add(call(&mut harness, n));
    }
    ((total.allocs(), total.deallocs()), remote(&mut harness))
}

/// The pooled reply with heap values (R3, N8.2): each value a reply
/// replaces goes back to the worker, so 1,000 calls allocate and free
/// nothing on the UI thread.
#[test]
fn a_thousand_calls_with_heap_values_allocate_and_free_nothing() {
    let (counts, last) = heap_calls(0);
    assert_eq!(
        last.value().map(String::as_str),
        Some("1064: a payload well past any inline size")
    );
    assert_eq!(
        counts,
        (0, 0),
        "1,000 calls allocated or freed on the UI thread"
    );
}

/// The stated cost (R13.8): a start after a failure frees the failure's
/// heap error on the UI thread (`Remote::begin`), once per retry, and
/// allocates nothing.
#[test]
fn a_start_after_a_heap_failure_frees_it_once() {
    let (counts, last) = heap_calls(1);
    assert!(
        matches!(last.error(), Some(Failure::App(e)) if e.starts_with("1064:")),
        "{last:?}"
    );
    assert_eq!(counts, (0, 1_000), "one free per start after a failure");
}

kui_core::state! {
    /// An order table of three keys, its values heap strings.
    struct Keyed {
        rows: Local<Rows<u32, String, ()>>,
        calls: Untracked<Calls<u32, u64, String, ()>>,
        scope: Untracked<Scope>,
    }
}

/// MT-5's 0 allocations: after 64 warm-up rounds, 1,000 rounds of three
/// keyed calls in flight at once, each round's starts inside a frame's
/// scope (F-497, the server's wake held), each key re-armed with a heap
/// value its answer replaces: the starts and every frame until the three
/// acks are applied allocate and free nothing on the UI thread.
#[test]
fn a_thousand_rounds_of_three_keyed_calls_allocate_and_free_nothing() {
    let (allocs, frees, held) = keyed_rounds(None);
    assert_eq!(
        (allocs, frees),
        (0, 0),
        "1,000 rounds of keyed calls allocated or freed on the UI thread"
    );
    assert!(held > 0, "no start's wake was held");
}

/// The control: a box planted in one round's starts counts once, its free
/// too.
#[test]
fn control_a_box_planted_in_one_round_of_keyed_calls_counts_once() {
    let (allocs, frees, _) = keyed_rounds(Some(500));
    assert_eq!((allocs, frees), (1, 1));
}

/// Rounds 1 to 64 (warm-up), then 1,000 counted, with `plant` boxing once
/// in that round's starts: the UI thread's allocations and frees, and the
/// wakes held.
fn keyed_rounds(plant: Option<u64>) -> (u64, u64, u64) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let st = harness.edit(|lease| {
        let (calls, rows, acks, server) = kui_tokio::calls::table(lease.changes(), 4);
        let mut scope = Scope::new(runtime.handle());
        scope
            .spawn(move |cancel| {
                server.serve(cancel, Serve::default(), |key: u32, n: u64| async move {
                    Ok(format!("{key}: {n}, a payload well past any inline size"))
                })
            })
            .expect("an open scope");
        let st = lease.insert_state(|cx| Keyed {
            rows: cx.local(rows),
            calls: Untracked::new(calls),
            scope: Untracked::new(scope),
        });
        lease.own_inbox(acks, st, |s: &mut Keyed, marks, ack| {
            // This desk reads no late answer.
            let _ = ack.apply(&mut s.rows, marks);
        });
        st
    });
    let pending = |harness: &mut Harness| {
        let lease = harness.core_mut().lease();
        lease
            .state(st)
            .expect("the state")
            .rows
            .get(&lease)
            .pending()
    };
    let round = |harness: &mut Harness, n: u64| {
        let before = Snapshot::now();
        let frame = kui_types::wake_defer::scope();
        harness.edit(|lease| {
            lease.update(st, |s, marks| {
                for key in 0..3 {
                    s.calls
                        .get_mut()
                        .try_start(&mut s.rows, marks, key, n)
                        .expect("a free row");
                }
                if plant == Some(n) {
                    drop(std::hint::black_box(Box::new(0_u8)));
                }
            });
        });
        drop(frame);
        let mut counts = Snapshot::now().since(before);
        let mut running = timing::Running::new();
        while pending(harness) > 0 {
            assert!(
                running.poll() < timing::MUST_COME,
                "round {n} never settled"
            );
            counts.add(harness.step().allocs);
            std::thread::yield_now();
        }
        counts
    };
    for n in 1..=64 {
        round(&mut harness, n);
    }
    let deferred = kui_types::wake_defer::counts().deferred;
    let mut total = Snapshot::default();
    for n in 65..65 + 1_000 {
        total.add(round(&mut harness, n));
    }
    let deferred = kui_types::wake_defer::counts().deferred - deferred;
    let lease = harness.core_mut().lease();
    let rows = lease.state(st).expect("the state").rows.get(&lease);
    assert_eq!(
        rows.get(2).and_then(Remote::value).map(String::as_str),
        Some("2: 1064, a payload well past any inline size")
    );
    (total.allocs(), total.deallocs(), deferred)
}

kui_core::state! {
    /// A table of five rows, and the late answers its cancels brought.
    struct Owing {
        rows: Local<Rows<u32, u64, ()>>,
        calls: Untracked<Calls<u32, u64, u64, ()>>,
        scope: Untracked<Scope>,
        late: Untracked<u64>,
    }
}

/// A serve's polls on its worker, and its calls.
#[derive(Default)]
struct Polls {
    /// Polls ended.
    polls: AtomicU64,
    /// Set by the test: a poll that begins now is counted.
    measuring: AtomicBool,
    /// Inside a counted poll.
    counting: AtomicBool,
    /// The counted polls' allocations on the worker.
    allocs: AtomicU64,
    /// Calls the handler made.
    started: AtomicU64,
    /// Calls dropped inside a counted poll.
    dropped: AtomicU64,
}

/// A call's guard: counts the call's drop inside a counted poll.
struct Dropped(Arc<Polls>);

impl Drop for Dropped {
    fn drop(&mut self) {
        if self.0.counting.load(Ordering::Relaxed) {
            self.0.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// F-623 (b): `table()` reserves no room for the server's owed answers on
/// the UI thread; the serve reserves one a row on its worker, as it starts.
/// So the poll that takes a cancel of every row's running call at once
/// (five `Lost`s owed: past `VecDeque`'s first growth, to four) allocates
/// nothing on the worker. Key 0's call answers first, so the ack inbox has
/// had its first push (macOS's std mutex boxes its lock at the first one)
/// before the counted polls begin; key 5 then takes its row. The cancels
/// are made in one frame whose wake is held, so one take gets all five.
///
/// The table's allocations on the UI thread are pinned at eleven: the
/// queue's shared ring and its slots (2); the ack inbox's shared end, its
/// two buffers, its two waker lists and its two parked-thread lists (7,
/// the last two since F-798a); the rows (1); the server's slots (1). None
/// for the owed answers (one more before F-623). A change to any of those
/// parts moves this count.
#[test]
fn a_tables_owed_answers_are_reserved_on_its_worker() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime");
    let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
    let polls = Arc::new(Polls::default());
    let (table, st) = owing(&mut harness, &runtime, &polls);
    let wait = |harness: &mut Harness, what: &str, done: &dyn Fn(&mut Harness) -> bool| {
        let mut running = timing::Running::new();
        while !done(harness) {
            assert!(running.poll() < timing::MUST_COME, "{what} never happened");
            harness.step();
            std::thread::yield_now();
        }
    };
    let start = |harness: &mut Harness, keys: std::ops::Range<u32>| {
        harness.edit(|lease| {
            lease.update(st, |s, marks| {
                for key in keys {
                    s.calls
                        .get_mut()
                        .try_start(&mut s.rows, marks, key, u64::from(key) + 10)
                        .expect("a free row");
                }
            });
        });
    };
    wait(&mut harness, "the serve's first poll", &|_| {
        polls.polls.load(Ordering::Acquire) > 0
    });
    start(&mut harness, 0..5);
    wait(
        &mut harness,
        "key 0's answer and the other calls' start",
        &|harness| {
            let lease = harness.core_mut().lease();
            let rows = lease.state(st).expect("the state").rows.get(&lease);
            polls.started.load(Ordering::Relaxed) == 5
                && rows.get(0).and_then(Remote::value) == Some(&10)
        },
    );
    start(&mut harness, 5..6);
    wait(&mut harness, "key 5's start", &|_| {
        polls.started.load(Ordering::Relaxed) == 6
    });
    polls.measuring.store(true, Ordering::Release);
    let frame = kui_types::wake_defer::scope();
    harness.edit(|lease| {
        lease.update(st, |s, marks| {
            for key in 1..6 {
                let cancelled = s.calls.get_mut().cancel(&mut s.rows, marks, key);
                assert!(matches!(cancelled, Ok(Some(_))), "{cancelled:?}");
            }
        });
    });
    drop(frame);
    wait(&mut harness, "the five cancels' late answers", &|harness| {
        let lease = harness.core_mut().lease();
        *lease.state(st).expect("the state").late.get(&lease) == 5
    });
    // The counted poll set `counting` before its pushes and clears it after
    // it has added its count.
    wait(&mut harness, "the counted poll's end", &|_| {
        !polls.counting.load(Ordering::Acquire)
    });
    assert_eq!(
        polls.dropped.load(Ordering::Relaxed),
        5,
        "the five cancels were taken in counted polls"
    );
    assert_eq!(
        polls.allocs.load(Ordering::Relaxed),
        0,
        "the polls that took the five cancels allocated on the worker"
    );
    assert_eq!(
        table,
        (11, 0),
        "table() on the UI thread: the queue, the inbox, the rows and the slots, nothing for the owed answers"
    );
}

/// A table of five rows served on `runtime`'s worker, its polls counted
/// into `polls`: key 0's call answers at once, every other key's never. Returns
/// `table()`'s allocations and frees on this thread, and the state.
fn owing(
    harness: &mut Harness,
    runtime: &tokio::runtime::Runtime,
    polls: &Arc<Polls>,
) -> ((u64, u64), kui_core::phase::StateId<Owing>) {
    harness.edit(|lease| {
        let mut made = None;
        let table = counted(|| {
            made = Some(kui_tokio::calls::table::<u32, u64, u64, ()>(
                lease.changes(),
                5,
            ));
        });
        let (calls, rows, acks, server) = made.expect("the table");
        let mut scope = Scope::new(runtime.handle());
        let worker = Arc::clone(polls);
        scope
            .spawn(move |cancel| async move {
                let calls = Arc::clone(&worker);
                let serve = server.serve(cancel, Serve::default(), move |key: u32, n: u64| {
                    calls.started.fetch_add(1, Ordering::Relaxed);
                    let guard = Dropped(Arc::clone(&calls));
                    async move {
                        let _guard = guard;
                        if key != 0 {
                            std::future::pending::<()>().await;
                        }
                        Ok(n)
                    }
                });
                let mut serve = std::pin::pin!(serve);
                std::future::poll_fn(|cx| {
                    let counted = worker.measuring.load(Ordering::Acquire);
                    worker.counting.store(counted, Ordering::Relaxed);
                    let before = Snapshot::now();
                    let poll = serve.as_mut().poll(cx);
                    let allocs = Snapshot::now().since(before).allocs();
                    if counted {
                        worker.allocs.fetch_add(allocs, Ordering::Relaxed);
                    }
                    // Published with the count: the test reads it after
                    // seeing this store.
                    worker.counting.store(false, Ordering::Release);
                    worker.polls.fetch_add(1, Ordering::Release);
                    poll
                })
                .await;
            })
            .expect("an open scope");
        let st = lease.insert_state(|cx| Owing {
            rows: cx.local(rows),
            calls: Untracked::new(calls),
            scope: Untracked::new(scope),
            late: Untracked::new(0),
        });
        lease.own_inbox(acks, st, |s: &mut Owing, marks, ack| {
            let _ = ack.apply(&mut s.rows, marks);
            if ack.take_late().is_some() {
                *s.late.get_mut() += 1;
            }
        });
        (table, st)
    })
}

/// MT-34: steady-state writes (`set`, `set_all`, `clear`, `clear_all`) and
/// lock-free reads (`get`, both populated, empty, and out-of-range keys) on
/// 1-word and 4-word `LatestTable`s allocate and free nothing on either the
/// writer or reader thread. Includes a positive control that plants one box.
#[test]
fn latest_table_steady_writes_and_reads_allocate_and_free_nothing() {
    fn exercise(plant: bool) -> (u64, u64) {
        let (table_1w, mut tx_1w) = LatestTable::<u16, u64>::new(64);
        let (table_4w, mut tx_4w) = LatestTable::<u16, [u64; 4]>::new(64);
        // Warm-up outside counted region.
        for k in 0..64_u16 {
            tx_1w.set(k, u64::from(k)).expect("in range");
            tx_4w.set(k, [u64::from(k); 4]).expect("in range");
        }
        let batch = [(0_u16, [99_u64; 4]), (1, [100; 4]), (63, [101; 4])];
        let mut checksum = 0_u64;
        let counts = counted(|| {
            for round in 0..2_000_u64 {
                let key = (round & 63) as u16;
                tx_1w.set(key, round + 1).expect("in range");
                tx_4w.set(key, [round + 1; 4]).expect("in range");
                checksum = checksum.wrapping_add(table_1w.get(key).unwrap_or(0));
                checksum = checksum.wrapping_add(table_4w.get(key).map_or(0, |w| w[0]));
                // Out-of-range read and write also allocate nothing.
                assert!(table_4w.get(99).is_none());
                assert!(tx_4w.set(99, [0; 4]).is_err());
                if round % 256 == 0 {
                    tx_4w.set_all(&batch).expect("in range");
                    let _ = tx_1w.clear(key);
                    assert!(table_1w.get(key).is_none());
                    tx_1w.set(key, round + 2).expect("in range");
                }
            }
            tx_1w.clear_all();
            tx_4w.clear_all();
            if plant {
                drop(std::hint::black_box(Box::new(42_u64)));
            }
        });
        std::hint::black_box(checksum);
        counts
    }

    assert_eq!(
        exercise(false),
        (0, 0),
        "steady LatestTable writes and reads allocated or freed"
    );
    assert_eq!(
        exercise(true),
        (1, 1),
        "positive control: planted box must count once"
    );
}
