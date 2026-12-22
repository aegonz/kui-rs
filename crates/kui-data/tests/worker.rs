//! The worker: its loop body driven by hand over a real row table and a
//! real inbox (commands, cancels, the gate, the frees, the wake), and the
//! thread itself (a burst, idle wakes, its end).

mod common;

use std::collections::BTreeMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use kui_core::cells::{Capacity, Changes, RowError, RowFeed, RowSlots, RowTable, RowTableTx};
use kui_core::inbox::{Budget, Inbox, InboxTx, Never};
use kui_data::ab::{Below, Columns, Rig, Rng, Row, VALUE};
use kui_data::testing::{Control, Pump, Turn};
use kui_data::{Point, PubMsg, Publication, SortSpec, Worker};

use common::{check, oracle, sums};

/// The UI's end: the inbox, the publication shown, and the row table's UI
/// ends (dropping the feed closes the table).
struct Ui {
    inbox: Inbox<PubMsg>,
    shown: Box<Publication>,
    feed: Option<RowFeed<Row>>,
    _slots: RowSlots<Row>,
    _changes: Changes,
}

impl Ui {
    /// Ingest everything waiting: returns how many publications applied.
    fn apply(&mut self) -> usize {
        self.inbox
            .drain(Budget::UNLIMITED, |msg| msg.take_into(&mut self.shown))
            .applied
    }
}

/// What [`setup`] gives: the UI, the row table's writer, the worker's row
/// end, the inbox's producer and the rows by key.
type Setup = (
    Ui,
    RowTableTx<Row>,
    kui_core::cells::RowWorker<Row>,
    InboxTx<PubMsg>,
    BTreeMap<u32, Row>,
);

/// A table of up to `max` keys holding `rows`, its UI end, an inbox of 3,
/// and what the worker gets: its row ends and the inbox's producer.
fn setup(max: u32, rows: &[Row]) -> Setup {
    let changes = Changes::new(64, || {});
    let table = RowTable::new(&changes, Capacity::new(max, max), 8);
    let (inbox, out) = Inbox::new(&changes, 3, Never);
    let mut keys = Vec::new();
    table.tx.extend(rows, &mut keys).expect("room for the rows");
    let live = keys.iter().copied().zip(rows.iter().copied()).collect();
    let ui = Ui {
        inbox,
        shown: Box::default(),
        feed: Some(table.feed),
        _slots: table.slots,
        _changes: changes,
    };
    (ui, table.tx, table.worker, out, live)
}

fn rows(n: usize, seed: u64) -> Vec<Row> {
    let mut rng = Rng::new(seed);
    (0..n).map(|_| rng.row()).collect()
}

/// A hand-driven pump: `setup` plus the pump and its control.
struct Hand {
    ui: Ui,
    tx: RowTableTx<Row>,
    pump: Pump<Columns>,
    control: Control<Columns>,
    live: BTreeMap<u32, Row>,
}

impl Hand {
    fn new(max: u32, rows: &[Row]) -> (Self, InboxTx<PubMsg>) {
        let (ui, tx, worker, out, live) = setup(max, rows);
        let spare = out.clone();
        let (pump, control) = Pump::new(worker, tx.clone(), Columns, out);
        let hand = Self {
            ui,
            tx,
            pump,
            control,
            live,
        };
        (hand, spare)
    }

    /// Turn until the pump would settle, with `hook` at each point.
    fn turns_with(&mut self, hook: &mut dyn FnMut(Point, &Control<Columns>)) {
        let control = &self.control;
        loop {
            match self.pump.turn(&mut |point| hook(point, control)) {
                Turn::Again => {}
                Turn::Wait => return,
                Turn::Exit => panic!("the pump ended"),
            }
        }
    }

    fn turns(&mut self) {
        self.turns_with(&mut |_, _| {});
    }

    /// As the thread does: turn, and turn again while something is due.
    /// False: it would park.
    fn run_until_parked(&mut self) {
        loop {
            self.turns();
            if !self.pump.settle() {
                return;
            }
        }
    }

    fn upsert(&mut self, key: u32, row: Row) {
        self.tx.upsert(key, row).expect("a live key");
        self.live.insert(key, row);
    }

    fn remove(&mut self, key: u32) {
        self.tx.remove(key).expect("a live key");
        self.live.remove(&key);
    }

    fn key(&self, at: usize) -> u32 {
        *self.live.keys().nth(at).expect("a live key")
    }
}

/// Poll `done` every millisecond for at most `secs` seconds.
fn until(secs: u64, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Wait until the worker is parked: in its wait, its turn count still for
/// 200 ms. A thread busy in a turn is not in its wait, however slowly a
/// loaded machine runs it; one woken and not run yet still looks parked, so
/// a test that wakes it waits for a turn first ([`turned`]).
fn parked(worker: &Worker<Columns>) {
    let mut last = worker.turns();
    let mut still = 0;
    until(60, "the worker to park", || {
        std::thread::sleep(Duration::from_millis(10));
        let now = worker.turns();
        still = if now == last && worker.waiting() {
            still + 1
        } else {
            0
        };
        last = now;
        still >= 20
    });
}

/// Wait until the worker took a turn past its `turns`th, then parked.
fn turned(worker: &Worker<Columns>, turns: u64) {
    until(60, "the worker to turn", || worker.turns() > turns);
    parked(worker);
}

/// 3,000 ticks at 1,000,000 rows. On the engine, exactly 1
/// publication attempt a take (1,000 rows first, to fail fast). On the
/// real thread and inbox, with the UI's drain held while the burst lands,
/// at most 2 successful pushes; the order then equals a fresh sort.
#[test]
fn burst_coalesces() {
    const N: usize = 1_000_000;
    let tick = |rng: &mut Rng, mut row: Row| {
        row.value = rng.below(1_000_000) as i64 - 500_000;
        row
    };
    // The engine.
    let one_attempt = |rows: usize, burst: usize| {
        let mut rig = Rig::new(rows, SortSpec::asc(VALUE), Rng::row);
        let readies = rig.engine.stats().readies;
        rig.write(burst, tick);
        assert!(rig.engine.take(&mut rig.rows) > 0);
        assert!(rig.publish());
        assert_eq!(
            rig.engine.stats().readies - readies,
            1,
            "one publication attempt for a take of {burst} ticks at {rows} rows"
        );
        rig
    };
    drop(one_attempt(1_000, 30));
    let rig = one_attempt(N, 3_000);
    let mut want: Vec<(i64, u32)> = rig
        .keys
        .iter()
        .map(|&key| (rig.tx.get(key).expect("live").value, key))
        .collect();
    want.sort_unstable();
    let want: Vec<u32> = want.into_iter().map(|(_, key)| key).collect();
    assert_eq!(rig.shown().order(), &want[..], "the engine's order");
    drop(rig);
    // The thread.
    let (mut ui, tx, rows, out, mut live) = setup(N as u32, &self::rows(N, 25));
    let worker = Worker::spawn(rows, tx.clone(), Columns, out);
    worker.sort_by(SortSpec::asc(VALUE));
    until(120, "the sorted publication", || {
        ui.apply();
        ui.shown.count() as usize == N && ui.shown.sort() == SortSpec::asc(VALUE)
    });
    parked(&worker);
    let pushes = worker.pushes();
    let mut rng = Rng::new(2_525);
    let keys: Vec<u32> = live.keys().copied().collect();
    let writes: Vec<(u32, Row)> = (0..3_000)
        .map(|_| {
            let key = keys[rng.below(N as u64) as usize];
            let row = tick(&mut rng, live[&key]);
            live.insert(key, row);
            (key, row)
        })
        .collect();
    let turns = worker.turns();
    tx.upsert_all(&writes).expect("live keys");
    // The drain is held: the worker pushes at most one, then waits.
    turned(&worker, turns);
    assert!(worker.pushes() - pushes <= 1);
    let want = oracle(&live, SortSpec::asc(VALUE), None);
    until(120, "the burst's order", || {
        ui.apply();
        ui.shown.order() == &want[..]
    });
    parked(&worker);
    assert!(
        worker.pushes() - pushes <= 2,
        "{} pushes for the burst",
        worker.pushes() - pushes
    );
    worker.stop();
}

/// A query that arrives during a full sort does not cancel it, but the
/// publication carries both the new sort and the new query, at every
/// point of the work.
#[test]
fn query_cancels_sort() {
    cancels_at_every_point(Arrives::QueryDuringSort);
}

/// A sort that arrives during a re-filter (or during the sort before
/// it) restarts the work as a full sort; the publication carries both, at
/// every point.
#[test]
fn sort_cancels_query() {
    cancels_at_every_point(Arrives::SortDuringFilter);
}

/// A sort and a query, each arriving at every point of a sort and a
/// re-filter: the publication carries the latest of both.
#[test]
fn latest_of_both() {
    cancels_at_every_point(Arrives::Both);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arrives {
    QueryDuringSort,
    SortDuringFilter,
    Both,
}

fn cancels_at_every_point(arrives: Arrives) {
    let rows = rows(10_000, 26);
    let mut at = 1;
    let mut cancelled_sorts = 0;
    loop {
        let (mut h, _) = Hand::new(10_000, &rows);
        h.run_until_parked();
        h.ui.apply();
        let shown = h.ui.shown.order().to_vec();
        let before = h.pump.engine().stats();
        // The first commands, then the newer ones at point `at`.
        let (first_sort, first_query) = (SortSpec::desc(VALUE), Some(Below(40)));
        let (sort, query) = match arrives {
            Arrives::QueryDuringSort => (first_sort, Some(Below(20))),
            Arrives::SortDuringFilter => (SortSpec::asc(VALUE), first_query),
            Arrives::Both => (SortSpec::asc(VALUE), Some(Below(20))),
        };
        h.control.sort_by(first_sort);
        h.control.set_query(first_query);
        let mut seen = 0;
        let mut landed = None;
        h.turns_with(&mut |point, control| {
            seen += 1;
            if seen == at {
                landed = Some(point);
                if sort != first_sort {
                    control.sort_by(sort);
                }
                if query != first_query {
                    control.set_query(query);
                }
            }
        });
        let Some(point) = landed else {
            break;
        };
        h.run_until_parked();
        h.ui.apply();
        check(&h.ui.shown, &h.live, sort, query, &shown);
        let after = h.pump.engine().stats();
        // The newer command restarts the work in hand once: a sort or a
        // filter for a newer sort; for a newer query, only the filter (a
        // query met during the sort waits for the boundary).
        assert_eq!(
            after.restarts - before.restarts,
            1,
            "the command at {point:?} restarted the work once"
        );
        let sorts = after.full_sorts - before.full_sorts;
        if sort == first_sort {
            assert_eq!(sorts, 1, "a query never re-sorts ({point:?})");
        } else {
            assert_eq!(sorts, 2, "a newer sort sorts again ({point:?})");
            cancelled_sorts += 1;
            if point == Point::Filter && query == first_query {
                assert_eq!(
                    after.filters - before.filters,
                    1,
                    "a newer sort lets the filter end"
                );
            }
        }
        at += 1;
    }
    assert!(at > 8, "{at} points");
    if arrives != Arrives::QueryDuringSort {
        assert!(cancelled_sorts > 3);
    }
}

/// The sort in hand asked for again, at every point of the work, cancels
/// nothing.
#[test]
fn the_same_sort_cancels_nothing() {
    let rows = rows(10_000, 27);
    let mut at = 1;
    loop {
        let (mut h, _) = Hand::new(10_000, &rows);
        h.run_until_parked();
        h.ui.apply();
        let before = h.pump.engine().stats();
        let (sort, query) = (SortSpec::desc(VALUE), Some(Below(40)));
        h.control.sort_by(sort);
        h.control.set_query(query);
        let mut seen = 0;
        h.turns_with(&mut |_, control| {
            seen += 1;
            if seen == at {
                control.sort_by(sort);
            }
        });
        if seen < at {
            break;
        }
        h.run_until_parked();
        h.ui.apply();
        check(&h.ui.shown, &h.live, sort, query, &[]);
        let after = h.pump.engine().stats();
        assert_eq!(after.restarts, before.restarts, "at point {at}");
        assert_eq!(after.full_sorts, before.full_sorts + 1);
        at += 1;
    }
    assert!(at > 8, "{at} points");
}

/// The app swaps its rows: a second worker, with its own table and inbox,
/// publishes to a UI that still shows the first one's box. That box comes
/// back through the new inbox as the new worker's spare, and must not carry
/// the first worker's link or order.
#[test]
fn a_box_from_another_worker() {
    let mut shown = Box::<Publication>::default();
    for seed in [1, 2, 3] {
        let rows = rows(200, seed);
        let (mut h, _) = Hand::new(200, &rows);
        std::mem::swap(&mut h.ui.shown, &mut shown);
        // The second one stays in key order: no sort change tells the UI
        // that the rows it shows are not the ones it anchors on.
        let sort = if seed == 2 {
            SortSpec::KEYS
        } else {
            SortSpec::asc(VALUE)
        };
        h.control.sort_by(sort);
        for seq in 1..=6 {
            h.run_until_parked();
            assert_eq!(h.pump.last_pushed(), seq);
            assert_eq!(h.ui.apply(), 1, "publication {seq} of worker {seed}");
            assert_eq!(h.pump.applied(), seq, "the apply told this worker");
            check(&h.ui.shown, &h.live, sort, None, &[]);
            assert_eq!(h.ui.shown.reordered(), seq == 1, "publication {seq}");
            let key = h.key(seq as usize);
            let mut row = h.live[&key];
            row.amount += 1;
            h.upsert(key, row);
        }
        std::mem::swap(&mut h.ui.shown, &mut shown);
    }
}

/// A removed key is freed at the worker's first wake after the UI
/// applied the publication that dropped it, with no extra publication, and
/// `insert` reuses it only then; so is a key inserted and removed between
/// takes, which no order held; and when the apply lands while the worker is
/// busy, the key is freed before its next wait.
#[test]
fn frees_after_apply() {
    let rows = rows(8, 2);
    let (mut h, _) = Hand::new(8, &rows);
    h.run_until_parked();
    assert_eq!(h.ui.apply(), 1);
    let spare = rows[0];
    // A remove: published, and freed only after the apply.
    let gone = h.key(3);
    h.remove(gone);
    h.turns();
    let pushes = h.pump.pushes();
    assert_eq!(h.pump.last_pushed(), 2);
    assert!(!h.pump.settle(), "nothing due before the apply: it parks");
    // A wake before the apply frees nothing.
    h.tx.nudge();
    assert!(h.pump.wait());
    h.turns();
    assert_eq!(h.tx.insert(spare), Err(RowError::Full), "not freed yet");
    assert!(!h.pump.settle());
    let nudges = h.pump.nudges();
    assert_eq!(h.ui.apply(), 1);
    assert_eq!(
        h.pump.nudges(),
        nudges + 1,
        "the parked worker asked for a wake"
    );
    assert!(h.pump.wait(), "the nudge ends the wait");
    h.run_until_parked();
    assert_eq!(h.pump.pushes(), pushes, "no extra publication");
    assert_eq!(h.tx.insert(spare), Ok(gone), "the freed key is reused");
    h.live.insert(gone, spare);
    h.run_until_parked();
    h.ui.apply();
    // Inserted and removed between takes: no order held it, and the UI is
    // told of it all the same (an app may have selected it), so it is freed
    // after that publication's apply too.
    let gone = h.key(5);
    h.remove(gone);
    h.run_until_parked();
    h.ui.apply();
    h.run_until_parked();
    let pushes = h.pump.pushes();
    let brief = h.tx.insert(spare).expect("the freed key");
    h.tx.remove(brief).expect("live");
    h.run_until_parked();
    assert_eq!(h.pump.pushes(), pushes + 1, "its release is published");
    assert_eq!(h.tx.insert(spare), Err(RowError::Full), "not freed yet");
    assert_eq!(h.ui.apply(), 1);
    assert_eq!(h.ui.shown.released(), [brief]);
    h.run_until_parked();
    assert_eq!(h.pump.pushes(), pushes + 1, "told once");
    assert_eq!(h.tx.insert(spare), Ok(brief), "freed after the apply");
    h.live.insert(brief, spare);
    h.run_until_parked();
    h.ui.apply();
    h.run_until_parked();
    // The apply lands while the worker is busy: no nudge, and the key is
    // freed before the worker's next wait.
    let gone = h.key(6);
    h.remove(gone);
    h.turns();
    let nudges = h.pump.nudges();
    assert_eq!(h.ui.apply(), 1);
    assert_eq!(h.pump.nudges(), nudges, "the busy worker asked for no wake");
    assert!(h.pump.settle(), "frees due before the wait");
    h.turns();
    assert_eq!(h.tx.insert(spare), Ok(gone));
}

/// Rows added and removed again and again while nothing is applied (a table
/// whose window shows no frame) wait for the publication after the one in
/// flight, one for them all: its apply gives every key back.
///
/// Breaks if a key removed before the worker saw it is never freed, or if
/// each costs a publication.
#[test]
fn keys_the_worker_never_saw_are_freed_by_one_apply() {
    let rows = rows(4, 3);
    let (mut h, _) = Hand::new(64, &rows);
    h.run_until_parked();
    let mut brief = Vec::new();
    for _ in 0..20 {
        for &row in &rows[..3] {
            let key = h.tx.insert(row).expect("room");
            h.tx.remove(key).expect("live");
            brief.push(key);
        }
        h.run_until_parked();
    }
    assert_eq!(
        h.tx.insert(rows[0]),
        Err(RowError::Full),
        "control: every key is taken"
    );
    assert_eq!(h.ui.apply(), 1, "the one in flight");
    h.run_until_parked();
    assert_eq!(h.ui.apply(), 1);
    assert_eq!(h.ui.shown.released().len(), 60, "one names them all");
    h.run_until_parked();
    let mut back: Vec<u32> = (0..60)
        .map(|_| h.tx.insert(rows[0]).expect("a freed key"))
        .collect();
    back.sort_unstable();
    brief.sort_unstable();
    assert_eq!(back, brief, "every one is back");
}

/// Removes, a reorder and total changes made while a publication is
/// in flight, and across a cancelled restart, carry into the next
/// publication: its released keys are freed after its apply, the flag is
/// set, the totals equal a fresh sum.
#[test]
fn carry_across_flight_and_restart() {
    let rows = rows(10_000, 6);
    let (mut h, _) = Hand::new(10_000, &rows);
    h.control.sort_by(SortSpec::asc(VALUE));
    h.run_until_parked();
    assert_eq!(h.ui.apply(), 1);
    let shown: Vec<u32> = h.ui.shown.order().to_vec();
    // A publication in flight.
    let key = h.key(0);
    let mut row = h.live[&key];
    row.amount += 1;
    h.upsert(key, row);
    h.turns();
    assert_eq!(h.pump.last_pushed(), 2);
    // While it flies: removes, a move, totals.
    let (a, b) = (shown[10], shown[20]);
    h.remove(a);
    h.remove(b);
    // A key both queries below keep, so it is in both orders.
    let moved = shown
        .iter()
        .copied()
        .find(|key| ![a, b].contains(key) && h.live[key].group < 30)
        .expect("a key in group 0..30");
    let mut row = h.live[&moved];
    row.value = 10_000_000;
    h.upsert(moved, row);
    for &key in &shown[100..110] {
        let mut row = h.live[&key];
        row.amount -= 1_000;
        h.upsert(key, row);
    }
    // And a query whose filter a newer query cancels.
    h.control.set_query(Some(Below(40)));
    let restarts = h.pump.engine().stats().restarts;
    let mut sent = false;
    h.turns_with(&mut |point, control| {
        if point == Point::Filter && !sent {
            sent = true;
            control.set_query(Some(Below(30)));
        }
    });
    assert!(sent);
    assert_eq!(h.pump.engine().stats().restarts, restarts + 1);
    assert_eq!(h.pump.last_pushed(), 2, "one publication in flight");
    assert!(!h.pump.settle());
    let spare = rows[0];
    assert_eq!(h.tx.insert(spare), Err(RowError::Full));
    assert_eq!(h.ui.apply(), 1);
    h.run_until_parked();
    assert_eq!(h.pump.last_pushed(), 3);
    assert_eq!(h.ui.apply(), 1);
    let p = &h.ui.shown;
    let mut released = p.released().to_vec();
    released.sort_unstable();
    let mut want = vec![a, b];
    want.sort_unstable();
    assert_eq!(released, want, "the removes carried");
    assert!(p.reordered(), "the move carried");
    assert_eq!(
        p.totals(),
        &sums(&h.live, Some(Below(30))),
        "the totals carried"
    );
    check(p, &h.live, SortSpec::asc(VALUE), Some(Below(30)), &shown);
    // Freed after its apply.
    h.run_until_parked();
    let reused = h.tx.insert(spare).expect("a freed key");
    assert!(reused == a || reused == b);
}

/// A scripted schedule (no clock): 300 batches of 300 ticks at
/// 100,000 rows, two batches a frame, the worker turning after each
/// batch: the order shown is never more than 2 batches behind, and ends
/// equal to the oracle.
#[test]
fn merge_ticks_lag() {
    let rows = rows(100_000, 7);
    let (mut h, _) = Hand::new(100_000, &rows);
    h.control.sort_by(SortSpec::asc(VALUE));
    h.run_until_parked();
    h.ui.apply();
    let keys: Vec<u32> = h.live.keys().copied().collect();
    let mut rng = Rng::new(77);
    // The batch each publication was filled after.
    let mut batch_of = vec![0_usize; 1];
    batch_of.push(0);
    let mut writes = Vec::with_capacity(300);
    let mut worst = 0;
    for batch in 1..=300 {
        writes.clear();
        for _ in 0..300 {
            let key = keys[rng.below(keys.len() as u64) as usize];
            let mut row = h.live[&key];
            row.value = rng.below(1_000_000) as i64 - 500_000;
            h.live.insert(key, row);
            writes.push((key, row));
        }
        h.tx.upsert_all(&writes).expect("live keys");
        let before = h.pump.last_pushed();
        h.run_until_parked();
        if h.pump.last_pushed() > before {
            batch_of.push(batch);
        }
        if batch % 2 == 0 {
            h.ui.apply();
            let shown = batch_of[h.ui.shown.seq() as usize];
            worst = worst.max(batch - shown);
            assert!(batch - shown <= 2, "batch {batch} shows batch {shown}");
        }
    }
    h.run_until_parked();
    h.ui.apply();
    h.run_until_parked();
    h.ui.apply();
    check(&h.ui.shown, &h.live, SortSpec::asc(VALUE), None, &[]);
    assert!(worst <= 2);
}

/// A hand-driven real inbox. A drain that swaps and stops on its
/// budget before the apply leaves the worker waiting for the next frame's
/// apply before it pushes; two of the worker's publications applied in one
/// drain (the second pushed while the drain ran) leave `applied` at the
/// newest.
#[test]
fn inbox_take_into() {
    let rows = rows(100, 10);
    let (mut h, mut spare) = Hand::new(100, &rows);
    h.run_until_parked();
    assert_eq!(h.ui.apply(), 1);
    assert_eq!(h.pump.applied(), 1);
    // Another producer's event first, then the worker's publication.
    spare.try_push_with(|_| {}).expect("room");
    let key = h.key(1);
    let mut row = h.live[&key];
    row.amount += 5;
    h.upsert(key, row);
    h.run_until_parked();
    assert_eq!(h.pump.last_pushed(), 2);
    // The drain swaps both, applies one, and stops on its budget.
    let drained =
        h.ui.inbox
            .drain(Budget::events(1), |msg| msg.take_into(&mut h.ui.shown));
    assert_eq!((drained.applied, drained.left), (1, 1));
    assert_eq!(h.pump.applied(), 1, "the publication is taken, not applied");
    // The inbox has room, but the worker waits for the apply.
    row.amount += 5;
    h.upsert(key, row);
    h.run_until_parked();
    assert_eq!(h.pump.last_pushed(), 2, "no push before the apply");
    // The next frame applies it; the worker, racing the drain, pushes the
    // next publication, which the same drain applies.
    let pump = &mut h.pump;
    let mut raced = false;
    let drained = h.ui.inbox.drain(Budget::UNLIMITED, |msg| {
        msg.take_into(&mut h.ui.shown);
        if !raced {
            raced = true;
            assert!(pump.settle(), "the apply made the push due");
            assert_eq!(pump.turn(&mut |_| {}), Turn::Wait);
        }
    });
    assert_eq!(drained.applied, 2);
    assert_eq!(h.pump.last_pushed(), 3);
    assert_eq!(h.pump.applied(), 3, "applied is the newest");
    assert_eq!(h.ui.shown.seq(), 3);
    check(&h.ui.shown, &h.live, SortSpec::KEYS, None, &[]);
}

/// Wakes that change nothing (a nudge, the same sort, the same query,
/// an upsert of the same row) publish nothing, and the thread parks (its
/// turn count stops moving). A publication with nothing behind it is
/// applied with 0 nudges.
#[test]
fn idle_publishes_nothing() {
    let rows = rows(1_000, 3);
    let (mut ui, tx, worker_end, out, live) = setup(1_000, &rows);
    let worker = Worker::spawn(worker_end, tx.clone(), Columns, out);
    worker.sort_by(SortSpec::asc(VALUE));
    until(30, "the sorted publication", || {
        ui.apply();
        ui.shown.count() == 1_000 && ui.shown.sort() == SortSpec::asc(VALUE)
    });
    parked(&worker);
    let (pushes, turns) = (worker.pushes(), worker.turns());
    tx.nudge();
    worker.sort_by(SortSpec::asc(VALUE));
    worker.set_query(None);
    let (&key, &row) = live.iter().next().expect("a row");
    tx.upsert(key, row).expect("live");
    // The wakes wake it.
    turned(&worker, turns);
    assert_eq!(worker.pushes(), pushes, "idle wakes publish nothing");
    let turns = worker.turns();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(worker.turns(), turns, "parked");
    // A change: one publication, applied with no nudge.
    let mut changed = row;
    changed.amount += 1;
    tx.upsert(key, changed).expect("live");
    until(30, "the change's publication", || worker.pushes() > pushes);
    parked(&worker);
    let nudges = worker.nudges();
    assert_eq!(ui.apply(), 1);
    assert_eq!(worker.nudges(), nudges, "nothing behind it: no nudge");
    parked(&worker);
    assert_eq!(worker.pushes(), pushes + 1);
    worker.stop();
}

/// The thread against a writer, a UI that commands it and applies at its
/// own pace: the order it ends with equals the oracle, and every removed
/// key comes back.
#[test]
fn a_running_worker_ends_equal_to_the_oracle() {
    const N: usize = 5_000;
    let rows = rows(N, 13);
    let (mut ui, tx, worker_end, out, mut live) = setup(N as u32, &rows);
    let worker = Worker::spawn(worker_end, tx.clone(), Columns, out);
    let (gone, kept): (Vec<u32>, Vec<u32>) = live.keys().partition(|&&key| key % 10 == 0);
    let writer = {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut rng = Rng::new(1_313);
            let mut last = BTreeMap::new();
            for batch in 0..400 {
                for _ in 0..50 {
                    let key = kept[rng.below(kept.len() as u64) as usize];
                    let row = rng.row();
                    tx.upsert(key, row).expect("live");
                    last.insert(key, row);
                }
                if let Some(&key) = gone.get(batch) {
                    tx.remove(key).expect("live");
                }
                if batch % 16 == 0 {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            (last, gone.into_iter().take(400).collect::<Vec<u32>>())
        })
    };
    let mut rng = Rng::new(31);
    while !writer.is_finished() {
        match rng.below(8) {
            0 => worker.sort_by(common::any_sort(&mut rng)),
            1 => worker.set_query(common::any_query(&mut rng)),
            2 => std::thread::sleep(Duration::from_millis(1)),
            _ => {
                ui.apply();
            }
        }
    }
    let (last, removed) = writer.join().expect("the writer");
    live.extend(last);
    live.retain(|key, _| !removed.contains(key));
    let (sort, query) = (SortSpec::desc(VALUE), Some(Below(50)));
    worker.sort_by(sort);
    worker.set_query(query);
    let want = oracle(&live, sort, query);
    until(60, "the final order", || {
        ui.apply();
        ui.shown.sort() == sort && ui.shown.order() == &want[..]
    });
    check(&ui.shown, &live, sort, query, &[]);
    // A last publication may carry only released keys; each key is freed
    // once its publication is applied.
    for _ in 0..removed.len() {
        until(60, "a removed key to come back", || {
            ui.apply();
            tx.insert(rows[0]).is_ok()
        });
    }
    assert_eq!(tx.insert(rows[0]), Err(RowError::Full));
    worker.stop();
}

/// Dropping the feed ends the thread (`wait` returns false); dropping
/// the inbox ends it (its push finds it closed); `stop` joins.
#[test]
fn close_and_stop() {
    let rows = rows(100, 4);
    // The feed dropped.
    let (mut ui, tx, worker_end, out, _) = setup(100, &rows);
    let worker = Worker::spawn(worker_end, tx.clone(), Columns, out);
    until(30, "the first publication", || ui.apply() > 0);
    drop(ui.feed.take());
    until(10, "the thread to end on the closed table", || {
        worker.is_finished()
    });
    // The inbox dropped: the next push finds it closed.
    let (mut ui, tx, worker_end, out, live) = setup(100, &rows);
    let worker = Worker::spawn(worker_end, tx.clone(), Columns, out);
    until(30, "the first publication", || ui.apply() > 0);
    parked(&worker);
    drop(ui.inbox);
    let (&key, &row) = live.iter().next().expect("a row");
    let mut changed = row;
    changed.amount += 1;
    // The sort is key order: the change moves nothing, so the worker goes
    // straight to its push.
    tx.upsert(key, changed).expect("live");
    until(10, "the thread to end on the closed inbox", || {
        worker.is_finished()
    });
    // The inbox dropped with a publication in flight: no push would find it
    // closed, the next wake does.
    let (ui, tx, worker_end, out, live) = setup(100, &rows);
    let worker = Worker::spawn(worker_end, tx.clone(), Columns, out);
    until(30, "the first push", || worker.pushes() == 1);
    parked(&worker);
    drop(ui.inbox);
    let (&key, &row) = live.iter().next().expect("a row");
    let mut changed = row;
    changed.amount += 1;
    tx.upsert(key, changed).expect("live");
    until(10, "the thread to end with a publication in flight", || {
        worker.is_finished()
    });
    // `stop` signals and joins.
    let (_ui, tx, worker_end, out, _) = setup(100, &rows);
    let worker = Worker::spawn(worker_end, tx.clone(), Columns, out);
    let (done, stopped) = mpsc::channel();
    std::thread::spawn(move || {
        worker.stop();
        done.send(()).expect("the test waits");
    });
    stopped
        .recv_timeout(Duration::from_secs(10))
        .expect("stop joins the thread");
}
