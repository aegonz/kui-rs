//! The engine driven without the thread, over a real row table: its order,
//! inverse, totals and flag against an oracle written apart from it, and
//! its allocations once warm.

mod common;

use std::collections::BTreeMap;

use kui_core::cells::{Capacity, Changes, RowFeed, RowSlots, RowTable, RowTableTx, RowWorker};
use kui_core::inbox::{Budget, Inbox, Never};
use kui_counters::alloc::{Counting, Snapshot};
use kui_data::ab::{AMOUNT, BLANK, Below, Columns, GROUP, NAME, Rig, Rng, Row, VALUE};
use kui_data::testing::{Pump, Turn};
use kui_data::{Engine, Go, Point, Publication, Ran, SortSpec};

use common::{any_query, any_sort, check, oracle, row, sums};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// An engine over a row table, publishing into a ring of 4 boxes (as the
/// inbox cycles them), each applied at once; and the oracle's copy of the
/// rows.
struct Harness {
    engine: Engine<Columns>,
    tx: RowTableTx<Row>,
    rows: RowWorker<Row>,
    boxes: [Box<Publication>; 4],
    next: usize,
    seq: u64,
    frees: Vec<u32>,
    /// What the table holds.
    live: BTreeMap<u32, Row>,
    sort: SortSpec,
    query: Option<Below>,
    /// The order the UI applied last.
    shown: Vec<u32>,
    publications: u64,
    /// Merges whose moved keys took the radix path.
    radix_merges: u64,
    _feed: RowFeed<Row>,
    _slots: RowSlots<Row>,
    _changes: Changes,
}

impl Harness {
    fn new(max: u32) -> Self {
        let changes = Changes::new(64, || {});
        let table = RowTable::new(&changes, Capacity::new(max, max), 8);
        Self {
            engine: Engine::new(Columns),
            tx: table.tx,
            rows: table.worker,
            boxes: std::array::from_fn(|_| Box::default()),
            next: 0,
            seq: 0,
            frees: Vec::new(),
            live: BTreeMap::new(),
            sort: SortSpec::KEYS,
            query: None,
            shown: Vec::new(),
            publications: 0,
            radix_merges: 0,
            _feed: table.feed,
            _slots: table.slots,
            _changes: changes,
        }
    }

    fn insert(&mut self, row: Row) -> u32 {
        let key = self.tx.insert(row).expect("room for the row");
        self.live.insert(key, row);
        key
    }

    fn upsert(&mut self, key: u32, row: Row) {
        self.tx.upsert(key, row).expect("a live key");
        self.live.insert(key, row);
    }

    fn remove(&mut self, key: u32) {
        self.tx.remove(key).expect("a live key");
        self.live.remove(&key);
    }

    fn sort_by(&mut self, sort: SortSpec) {
        self.sort = sort;
        self.engine.set_sort(sort);
    }

    fn set_query(&mut self, query: Option<Below>) {
        self.query = query;
        self.engine.set_query(query);
    }

    /// A key from the live ones, picked by `rng`.
    fn any_key(&self, rng: &mut Rng) -> u32 {
        let at = rng.below(self.live.len() as u64) as usize;
        *self.live.keys().nth(at).expect("a live key")
    }

    /// Take, then run to the end.
    fn work(&mut self) {
        self.engine.take(&mut self.rows);
        let sorts = self.engine.stats().full_sorts;
        let mut radix = false;
        while self.engine.run(&mut |point| {
            radix |= point == Point::RadixPass;
            Go::On
        }) == Ran::Restart
        {}
        if radix && self.engine.stats().full_sorts == sorts {
            self.radix_merges += 1;
        }
    }

    /// Publish if anything changed: fill the next box, check it, apply it
    /// and free its released keys. Returns whether it published.
    fn publish(&mut self) -> bool {
        if !self.engine.changed() {
            return false;
        }
        self.seq += 1;
        let at = self.next;
        self.next = (at + 1) % 4;
        self.engine.fill(&mut self.boxes[at], self.seq);
        self.engine.accept(&mut self.frees);
        let p = &self.boxes[at];
        assert_eq!(p.seq(), self.seq);
        check(p, &self.live, self.sort, self.query, &self.shown);
        self.shown.clear();
        self.shown.extend_from_slice(p.order());
        let _ = self.rows.free(&self.frees);
        self.publications += 1;
        true
    }

    /// The box last filled.
    fn last(&self) -> &Publication {
        &self.boxes[(self.next + 3) % 4]
    }

    /// Work and publish, and check the engine's own order and totals.
    fn step(&mut self) -> bool {
        self.work();
        assert_eq!(
            self.engine.order(),
            &oracle(&self.live, self.sort, self.query)[..],
            "the engine's order"
        );
        assert_eq!(self.engine.totals(), &sums(&self.live, self.query));
        self.publish()
    }
}

/// 2,000 seeded random ops (inserts, upserts of every kind, removes,
/// sort and direction changes, query sets and clears, keys inserted and
/// removed between takes, bulk ticks that move most rows), with cancels at
/// random points of the work. Each publication equals the oracle: the
/// order, its inverse, the count, the totals, the sort, and the flag
/// whenever keys in both orders moved. The boxes cycle, so a box that holds
/// an old order is caught.
#[test]
fn engine_matches_oracle() {
    let (h, cancels) = random_ops(0xD0_01, 600, 2_000, 2_000);
    assert!(h.publications > 300, "{} publications", h.publications);
    assert!(cancels > 10, "{cancels} cancels");
    let stats = h.engine.stats();
    assert!(stats.merges > 100 && stats.full_sorts > 50 && stats.filters > 50);
}

/// The same at 26,000 rows, 400 ops: full sorts, and the merges of its bulk
/// ticks (3,000 rows), past the size where the radix sort's digits widen.
#[test]
fn engine_matches_oracle_large() {
    let (h, _) = random_ops(0xD0_02, 26_000, 400, 3_000);
    assert!(h.radix_merges > 3, "{} radix merges", h.radix_merges);
    assert!(h.engine.stats().full_sorts > 10);
}

/// `ops` random ops over a table that starts with `rows` rows, its bulk
/// ticks of `bulk` writes: the harness, and the cancels that restarted.
fn random_ops(seed: u64, rows: usize, ops: usize, bulk: usize) -> (Harness, u32) {
    let most = rows * 5 / 2;
    let mut h = Harness::new(most as u32 + 500);
    let mut rng = Rng::new(seed);
    for _ in 0..rows {
        let row = row(&mut rng);
        h.insert(row);
    }
    h.sort_by(SortSpec::asc(VALUE));
    assert!(h.step());
    let mut cancels = 0;
    for _ in 0..ops {
        match rng.below(100) {
            0..15 => {
                if h.live.len() < most {
                    let row = row(&mut rng);
                    h.insert(row);
                } else {
                    let key = h.any_key(&mut rng);
                    h.remove(key);
                }
            }
            15..55 => {
                let key = h.any_key(&mut rng);
                let mut new = h.live[&key];
                match rng.below(8) {
                    0 => new.value = common::value(&mut rng),
                    1 => new.value = BLANK,
                    2 => new.value = rng.below(100) as i64,
                    3 => new.amount = rng.below(1_000) as i64 - 300,
                    4 => new.group = rng.below(8) as u16,
                    5 if new.name != [0; 16] => new.name[15] = b'a' + rng.below(3) as u8,
                    6 => new.name = common::name(&mut rng),
                    _ => new = row(&mut rng),
                }
                h.upsert(key, new);
            }
            55..65 if h.live.len() > 100 => {
                let key = h.any_key(&mut rng);
                h.remove(key);
            }
            65..69 => {
                // A bulk tick: more moved keys than the comparison path
                // takes.
                let keys: Vec<u32> = h.live.keys().copied().collect();
                for _ in 0..bulk {
                    let key = keys[rng.below(keys.len() as u64) as usize];
                    h.upsert(key, row(&mut rng));
                }
            }
            69..75 => {
                let sort = any_sort(&mut rng);
                h.sort_by(sort);
            }
            75..83 => {
                let query = any_query(&mut rng);
                h.set_query(query);
            }
            83..85 => {
                // Inserted and removed between takes: never mirrored.
                let key = h.insert(row(&mut rng));
                h.remove(key);
            }
            _ => {
                // Work with a newer command at a random point.
                h.engine.take(&mut h.rows);
                // A merge has 2 points (3 with a filter), a sort more.
                let (at, sort_wins) = (1 + rng.below(6), rng.below(2) == 0);
                let (sort, query) = (any_sort(&mut rng), any_query(&mut rng));
                let mut points = 0;
                let ran = h.engine.run(&mut |_| {
                    points += 1;
                    match (points == at, sort_wins) {
                        (true, true) => Go::Sort,
                        (true, false) => Go::Query,
                        (false, _) => Go::On,
                    }
                });
                if ran == Ran::Restart {
                    cancels += 1;
                }
                // The newer command lands, as the worker reads both slots
                // on its next turn.
                if sort_wins {
                    h.sort_by(sort);
                } else {
                    h.set_query(query);
                }
                h.step();
            }
        }
        if rng.below(3) == 0 {
            h.step();
        }
    }
    h.step();
    (h, cancels)
}

/// A merge cancelled at either of its points leaves the work to a full
/// sort, which catches up; the sort that cancelled it may even be the one
/// in hand.
#[test]
fn a_cancelled_merge_catches_up() {
    let mut h = Harness::new(1_000);
    let mut rng = Rng::new(5);
    for _ in 0..800 {
        h.insert(row(&mut rng));
    }
    h.sort_by(SortSpec::asc(VALUE));
    h.step();
    for at in 1..=2 {
        for _ in 0..20 {
            let key = h.any_key(&mut rng);
            let mut new = h.live[&key];
            new.value = rng.below(1_000) as i64;
            h.upsert(key, new);
        }
        h.engine.take(&mut h.rows);
        let merges = h.engine.stats().merges;
        let mut seen = 0;
        let ran = h.engine.run(&mut |point| {
            assert_eq!(point, Point::MergePhase);
            seen += 1;
            if seen == at { Go::Sort } else { Go::On }
        });
        assert_eq!(ran, Ran::Restart, "cancelled at point {at}");
        assert_eq!(h.engine.stats().merges, merges + 1);
        let sorts = h.engine.stats().full_sorts;
        assert!(h.step());
        assert_eq!(h.engine.stats().full_sorts, sorts + 1);
    }
}

/// The same when so many rows moved that a full sort runs instead of a
/// merge: cancelled at any point by the sort in hand, it still owes the
/// work.
#[test]
fn a_cancelled_sort_of_many_moved_catches_up() {
    let mut h = Harness::new(1_000);
    let mut rng = Rng::new(15);
    for _ in 0..800 {
        h.insert(row(&mut rng));
    }
    h.sort_by(SortSpec::asc(VALUE));
    h.step();
    let mut at = 1;
    loop {
        for key in h.live.keys().copied().collect::<Vec<u32>>() {
            h.upsert(key, row(&mut rng));
        }
        h.engine.take(&mut h.rows);
        let merges = h.engine.stats().merges;
        let mut seen = 0;
        let ran = h.engine.run(&mut |_| {
            seen += 1;
            if seen == at { Go::Sort } else { Go::On }
        });
        assert_eq!(h.engine.stats().merges, merges, "a full sort, not a merge");
        if ran == Ran::Done {
            break;
        }
        assert!(h.step(), "cancelled at point {at}");
        at += 1;
    }
    assert!(at > 2, "{at} points");
}

/// Where most rows tie on the radix key, half of them moving still merges
/// (a full sort would sort every tie afresh); where few do, it is a full
/// sort.
#[test]
fn a_tied_column_merges() {
    let mut h = Harness::new(4_000);
    let mut rng = Rng::new(16);
    for _ in 0..4_000 {
        h.insert(row(&mut rng));
    }
    for (col, merges) in [(NAME, 1), (VALUE, 0)] {
        h.sort_by(SortSpec::asc(col));
        h.step();
        for at in 0..2_000 {
            let key = *h.live.keys().nth(at).expect("a live key");
            let mut new = h.live[&key];
            new.name = common::name(&mut rng);
            new.value = rng.below(1 << 40) as i64;
            h.upsert(key, new);
        }
        let before = h.engine.stats();
        h.step();
        let after = h.engine.stats();
        assert_eq!(after.merges - before.merges, merges, "column {col}");
        assert_eq!(after.full_sorts - before.full_sorts, 1 - merges);
    }
}

/// In key order nothing is sorted, either way: no radix pass, no tie pass.
#[test]
fn key_order_sorts_nothing() {
    let mut h = Harness::new(5_000);
    let mut rng = Rng::new(6);
    for _ in 0..4_000 {
        h.insert(row(&mut rng));
    }
    let mut desc = SortSpec::KEYS;
    desc.dir = kui_data::Dir::Desc;
    for sort in [SortSpec::KEYS, desc, SortSpec::KEYS] {
        h.sort_by(sort);
        h.engine.take(&mut h.rows);
        let ran = h.engine.run(&mut |point| {
            assert!(
                !matches!(point, Point::RadixPass | Point::TiePass),
                "{point:?} in key order"
            );
            Go::On
        });
        assert_eq!(ran, Ran::Done);
        assert!(h.step());
    }
}

/// A box another engine filled holds that engine's order, whatever the two
/// engines' counts of rebuilds: the next fill copies.
#[test]
fn a_box_from_another_engine() {
    let mut shown = Box::<Publication>::default();
    for seed in 1..=3 {
        let mut h = Harness::new(100);
        let mut rng = Rng::new(seed);
        for _ in 0..50 {
            h.insert(row(&mut rng));
        }
        h.sort_by(SortSpec::asc(VALUE));
        h.work();
        h.engine.fill(&mut shown, 1);
        check(&shown, &h.live, h.sort, None, &[]);
    }
}

/// An engine with no rows has nothing to publish: the box the UI starts
/// with already equals it.
#[test]
fn an_empty_engine_publishes_nothing() {
    let mut h = Harness::new(10);
    h.work();
    assert!(!h.engine.changed());
    h.insert(Row::default());
    assert!(h.step());
}

/// The totals equal a fresh `i128` sum over the rows the query keeps
/// after every op: inserts, upserts of the totaled and the filtered
/// columns, removes, and query changes.
#[test]
fn totals_follow_filter() {
    let mut h = Harness::new(1_000);
    let mut rng = Rng::new(27);
    for _ in 0..300 {
        h.insert(row(&mut rng));
    }
    h.sort_by(SortSpec::desc(AMOUNT));
    h.step();
    for op in 0..600 {
        match op % 6 {
            0 => {
                h.insert(row(&mut rng));
            }
            1 => {
                let key = h.any_key(&mut rng);
                let mut new = h.live[&key];
                new.amount = i64::MAX / 4 - rng.below(1_000) as i64;
                h.upsert(key, new);
            }
            2 => {
                let key = h.any_key(&mut rng);
                let mut new = h.live[&key];
                new.group = rng.below(8) as u16;
                new.value = common::value(&mut rng);
                h.upsert(key, new);
            }
            3 => {
                let key = h.any_key(&mut rng);
                h.remove(key);
            }
            _ => {
                let query = any_query(&mut rng);
                h.set_query(query);
            }
        }
        h.work();
        assert_eq!(
            h.engine.totals(),
            &sums(&h.live, h.query),
            "the totals after op {op}"
        );
        h.publish();
    }
}

/// Blanks sort last under `Asc` and `Desc`, on both blankable
/// columns, through a full sort and through a merge (keys turning blank,
/// blanks turning into values).
#[test]
fn blanks_last_both_ways() {
    let mut h = Harness::new(1_000);
    let mut rng = Rng::new(8);
    for i in 0..400 {
        let mut row = row(&mut rng);
        if i % 4 == 0 {
            row.value = BLANK;
            row.name = [0; 16];
        }
        h.insert(row);
    }
    for col in [VALUE, NAME] {
        for sort in [SortSpec::asc(col), SortSpec::desc(col), SortSpec::asc(col)] {
            h.sort_by(sort);
            h.step();
            let order = h.engine.order();
            let first_blank = order
                .iter()
                .position(|key| common::blank(&h.live[key], col))
                .expect("some blanks");
            assert!(
                order[first_blank..]
                    .iter()
                    .all(|key| common::blank(&h.live[key], col)),
                "blanks last after a full sort, {sort:?}"
            );
            // Through a merge: a few keys each way.
            for _ in 0..5 {
                let key = h.any_key(&mut rng);
                let mut new = h.live[&key];
                if common::blank(&new, col) {
                    new.value = rng.below(1_000) as i64;
                    new.name = *b"cccccccczzzzzzzz";
                } else {
                    new.value = BLANK;
                    new.name = [0; 16];
                }
                h.upsert(key, new);
            }
            h.step();
            assert!(h.engine.stats().merges > 0);
        }
    }
}

/// A tick that moves a key on the sort column sets `reordered`, and
/// so does a key that moves while out of the query and comes back, and a
/// sort change; a tick on another column, an insert, a remove, a query
/// change and a key that moves out of the query for good do not.
#[test]
fn reordered_flag() {
    let mut h = Harness::new(2_000);
    let mut rng = Rng::new(9);
    for _ in 0..1_000 {
        let mut row = row(&mut rng);
        row.value = rng.below(1_000_000) as i64;
        h.insert(row);
    }
    h.sort_by(SortSpec::asc(VALUE));
    assert!(h.step());
    // A tick on the sort column that moves the first key to the end.
    let first = h.engine.order()[0];
    let mut new = h.live[&first];
    new.value = 10_000_000;
    h.upsert(first, new);
    assert!(h.step());
    assert!(h.last().reordered(), "a key moved");
    // A tick on another column.
    let key = h.any_key(&mut rng);
    let mut new = h.live[&key];
    new.amount += 7;
    h.upsert(key, new);
    assert!(h.step());
    assert!(!h.last().reordered(), "a tick on another column");
    // An insert.
    let mut row = row(&mut rng);
    row.value = 42;
    let added = h.insert(row);
    assert!(h.step());
    assert!(!h.last().reordered(), "an insert");
    // A remove.
    h.remove(added);
    assert!(h.step());
    assert!(!h.last().reordered(), "a remove");
    // A query change.
    h.set_query(Some(Below(4)));
    assert!(h.step());
    assert!(!h.last().reordered(), "a query change");
    // A shown key that leaves the query, moves while out of it and comes
    // back, over three takes before the next publication: it is in both
    // orders, in a new place.
    let back = h.last().order()[0];
    let mut new = h.live[&back];
    new.group = 100;
    h.upsert(back, new);
    h.work();
    new.value = 20_000_000;
    h.upsert(back, new);
    h.work();
    new.group = 0;
    h.upsert(back, new);
    assert!(h.step());
    assert_eq!(h.last().order().last(), Some(&back));
    assert!(h.last().reordered(), "a key moved while out of the query");
    // A shown key that moves and leaves the query for good is in one order
    // only.
    let gone = h.last().order()[0];
    let mut new = h.live[&gone];
    new.group = 100;
    new.value = 30_000_000;
    h.upsert(gone, new);
    assert!(h.step());
    assert!(!h.last().reordered(), "a key that moved out of the query");
    // The same through query changes alone: a shown key hidden by a query,
    // moved, and shown again by the next one.
    let back = h.last().order()[0];
    let query = h.query;
    h.set_query(Some(Below(h.live[&back].group)));
    h.work();
    let mut new = h.live[&back];
    new.value = 40_000_000;
    h.upsert(back, new);
    h.work();
    h.set_query(query);
    assert!(h.step());
    assert_eq!(h.last().order().last(), Some(&back));
    assert!(h.last().reordered(), "a key moved while a query hid it");
    // A sort change.
    h.sort_by(SortSpec::desc(VALUE));
    assert!(h.step());
    assert!(h.last().reordered(), "a sort change");
}

/// A publication says that the query changed since the last one the UI
/// took, whatever else did: a change that waited for a publication is told
/// by the first that comes, and only by that one. A tick, an insert and a
/// re-sort are none.
///
/// Breaks if a query change is not told, is told twice, or is lost while
/// no publication is taken.
#[test]
fn refiltered_flag() {
    let mut h = Harness::new(2_000);
    let mut rng = Rng::new(9);
    for _ in 0..1_000 {
        let row = row(&mut rng);
        h.insert(row);
    }
    assert!(h.step());
    assert!(!h.last().refiltered(), "rows alone");
    h.set_query(Some(Below(4)));
    assert!(h.step());
    assert!(h.last().refiltered(), "a query change");
    let row = Row {
        group: 0,
        ..row(&mut rng)
    };
    h.insert(row);
    assert!(h.step());
    assert!(!h.last().refiltered(), "told once: an insert after it");
    h.sort_by(SortSpec::asc(VALUE));
    assert!(h.step());
    assert!(!h.last().refiltered(), "a sort change");
    // A query change and more work before the next publication.
    h.set_query(Some(Below(2)));
    h.work();
    let row = Row { group: 0, ..row };
    h.insert(row);
    h.sort_by(SortSpec::desc(VALUE));
    assert!(h.step());
    assert!(h.last().refiltered(), "it waited for the publication");
    assert!(h.last().reordered(), "control: with the re-sort");
    h.set_query(None);
    assert!(h.step());
    assert!(h.last().refiltered(), "no query is a query change too");
}

/// A key whose radix key is equal but whose tie input changed (text
/// past the 8-byte prefix) moves to its new place, with `reordered` set;
/// and a change between blank and value moves the key, both ways.
#[test]
fn tie_change_moves() {
    let mut h = Harness::new(100);
    let mut rng = Rng::new(12);
    let mut keys = Vec::new();
    for tail in [b"aaaaaaaa", b"bbbbbbbb", b"cccccccc", b"dddddddd"] {
        let mut row = row(&mut rng);
        row.name[..8].copy_from_slice(b"samepref");
        row.name[8..].copy_from_slice(tail);
        row.value = keys.len() as i64;
        keys.push(h.insert(row));
    }
    h.sort_by(SortSpec::asc(NAME));
    assert!(h.step());
    assert_eq!(h.engine.order(), &keys[..]);
    // The first key's tail now sorts last: same prefix, new place.
    let mut new = h.live[&keys[0]];
    new.name[8..].copy_from_slice(b"zzzzzzzz");
    h.upsert(keys[0], new);
    assert!(h.step());
    assert_eq!(h.engine.order(), &[keys[1], keys[2], keys[3], keys[0]]);
    assert!(h.last().reordered(), "the tie change moved a key");
    // A value turned blank goes last; a blank turned value comes back.
    h.sort_by(SortSpec::asc(VALUE));
    assert!(h.step());
    assert_eq!(h.engine.order(), &keys[..]);
    let mut new = h.live[&keys[1]];
    new.value = BLANK;
    h.upsert(keys[1], new);
    assert!(h.step());
    assert_eq!(h.engine.order(), &[keys[0], keys[2], keys[3], keys[1]]);
    let mut new = h.live[&keys[1]];
    new.value = -5;
    h.upsert(keys[1], new);
    assert!(h.step());
    assert_eq!(h.engine.order(), &[keys[1], keys[0], keys[2], keys[3]]);
}

/// Merges (both paths), re-sorts (with and without the tie pass),
/// query changes, removes and frees, and fills cycling all 4 boxes
/// allocate nothing once warm, at a fixed key count.
#[test]
fn no_allocation_after_warm_up() {
    let mut rig = Rig::new(20_000, SortSpec::asc(VALUE), Rng::row);
    let mut removed = Vec::with_capacity(100);
    let mut spare = Vec::with_capacity(100);
    let mut cycle = |rig: &mut Rig| {
        let settle = |rig: &mut Rig| {
            rig.engine.take(&mut rig.rows);
            rig.publish();
        };
        // Ticks: the comparison path, then the radix path.
        for k in [300, 2_000] {
            rig.write(k, |rng, mut row| {
                row.value = rng.below(1_000_000) as i64 - 500_000;
                row
            });
            let merges = rig.engine.stats().merges;
            settle(rig);
            assert_eq!(rig.engine.stats().merges, merges + 1, "{k} ticks merge");
        }
        // Re-sorts, one with long tie runs.
        for sort in [
            SortSpec::desc(VALUE),
            SortSpec::asc(GROUP),
            SortSpec::desc(NAME),
            SortSpec::asc(VALUE),
        ] {
            rig.engine.set_sort(sort);
            settle(rig);
        }
        // Query changes.
        rig.engine.set_query(Some(Below(20)));
        settle(rig);
        rig.engine.set_query(None);
        settle(rig);
        // Removes, then inserts that reuse the freed keys.
        removed.clear();
        spare.clear();
        for at in 0..100 {
            let key = rig.keys[at * 7];
            removed.push(key);
            spare.push(rig.tx.get(key).expect("a live key"));
        }
        rig.tx.remove_all(&removed).expect("live keys");
        settle(rig);
        for (n, &row) in spare.iter().enumerate() {
            let key = rig.tx.insert(row).expect("a freed key");
            rig.keys[n * 7] = key;
        }
        settle(rig);
    };
    for _ in 0..4 {
        cycle(&mut rig);
    }
    let copies = rig.engine.stats().order_copies;
    let start = Snapshot::now();
    for _ in 0..2 {
        cycle(&mut rig);
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(counts.allocs, 0, "allocations once warm: {counts:?}");
    assert!(rig.engine.stats().order_copies > copies);
}

/// The same through the worker's loop body and a real inbox: ticks, a re-sort,
/// a query and a remove, each turned, pushed, applied and freed, allocate
/// nothing once warm.
#[test]
fn the_pump_allocates_nothing_once_warm() {
    let changes = Changes::new(64, || {});
    let mut table = RowTable::new(&changes, Capacity::new(3_000, 3_000), 8);
    let (mut inbox, out) = Inbox::new(&changes, 3, Never);
    let mut rng = Rng::new(55);
    let rows: Vec<Row> = (0..3_000).map(|_| rng.row()).collect();
    let mut keys = Vec::new();
    table.tx.extend(&rows, &mut keys).expect("room");
    let (mut pump, control) = Pump::new(table.worker, table.tx.clone(), Columns, out);
    let mut shown = Box::<Publication>::default();
    let mut cycle = || {
        let mut settle = || {
            loop {
                while pump.turn(&mut |_| {}) == Turn::Again {}
                if pump.settle() {
                    continue;
                }
                let applied = inbox
                    .drain(Budget::UNLIMITED, |msg| msg.take_into(&mut shown))
                    .applied;
                table.feed.drain(Budget::UNLIMITED, |_, _| {});
                if applied == 0 {
                    break;
                }
            }
        };
        for _ in 0..20 {
            let key = keys[rng.below(keys.len() as u64) as usize];
            let mut row = table.tx.get(key).expect("live");
            row.value = rng.below(1_000_000) as i64;
            table.tx.upsert(key, row).expect("live");
        }
        settle();
        for sort in [SortSpec::desc(VALUE), SortSpec::asc(NAME)] {
            control.sort_by(sort);
            settle();
        }
        for query in [Some(Below(20)), None] {
            control.set_query(query);
            settle();
        }
        let row = table.tx.get(keys[7]).expect("live");
        table.tx.remove(keys[7]).expect("live");
        settle();
        keys[7] = table.tx.insert(row).expect("the key was freed");
        settle();
    };
    for _ in 0..4 {
        cycle();
    }
    let start = Snapshot::now();
    for _ in 0..3 {
        cycle();
    }
    let counts = Snapshot::now().since(start).region(0);
    assert_eq!(counts.allocs, 0, "allocations once warm: {counts:?}");
}

/// The control: the counter sees an allocation on this thread.
#[test]
fn the_counter_counts() {
    let start = Snapshot::now();
    let v: Vec<u64> = std::hint::black_box(Vec::with_capacity(8));
    drop(v);
    assert!(Snapshot::now().since(start).region(0).allocs >= 1);
}

/// A run asks at every kind of point, and a stop ends any work.
#[test]
fn a_stop_ends_any_work() {
    let mut h = Harness::new(20_000);
    let mut rng = Rng::new(3);
    for _ in 0..10_000 {
        h.insert(row(&mut rng));
    }
    h.sort_by(SortSpec::asc(NAME));
    h.set_query(Some(Below(5)));
    h.engine.take(&mut h.rows);
    let mut points = Vec::new();
    assert_eq!(
        h.engine.run(&mut |point| {
            points.push(point);
            Go::On
        }),
        Ran::Done
    );
    for kind in [
        Point::Gather,
        Point::RadixPass,
        Point::TiePass,
        Point::Boundary,
        Point::Filter,
    ] {
        assert!(points.contains(&kind), "{kind:?} in {points:?}");
    }
    h.publish();
    for at in 1..=points.len() {
        h.sort_by(if at % 2 == 0 {
            SortSpec::desc(NAME)
        } else {
            SortSpec::asc(NAME)
        });
        h.set_query(Some(Below(at as u16 % 8)));
        let mut seen = 0;
        let ran = h.engine.run(&mut |_| {
            seen += 1;
            if seen == at { Go::Stop } else { Go::On }
        });
        assert!(matches!(ran, Ran::Stopped | Ran::Done));
        h.step();
    }
}
