//! The data workloads, shared by the perfcheck bench (`benches/data.rs`)
//! and the timing check's `data/` family (kui-render-bench), so both time
//! the same steps. Not API.
//!
//! A [`Rig`] is a real row table and an [`Engine`] driven on the calling
//! thread, publishing into a ring of 4 boxes as the inbox cycles them (the
//! one shown, two parked in the inbox's buffers, the worker's spare), each
//! publication applied at once. A [`Load`] splits each frame into its
//! writes ([`Load::prepare`], untimed: they are the writers' cost) and the
//! worker's step ([`Load::step`]: take, work, the order's rebuild and a
//! box's fill).
//!
//! - `data/resort_100k`, `data/resort_1m`: a sort change (the direction
//!   flips) at 100,000 and 1,000,000 rows: a full sort.
//! - `data/merge_ticks_300_100k`: 300 rows of 100,000 change their sorted
//!   value: a merge.
//! - `data/burst_3000_1m`: 3,000 rows of 1,000,000 change their sorted
//!   value in one burst: one take, one merge, one publication.
//! - `data/totals_only_1m`: 300 rows of 1,000,000 change only a totaled
//!   column the sort does not use: no order copy once the 4 boxes hold the
//!   current order.
//! - `data/query_1m`: a query change at 1,000,000 rows: a re-filter.
//! - `data/tie_worst_1m`: a sort change on a text column whose 1,000,000
//!   rows share one 8-byte prefix: the radix passes are skipped and the tie
//!   pass sorts one run of every row.

use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::{self, AtomicU64};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kui_core::cells::{Capacity, Changes, RowFeed, RowSlots, RowTable, RowTableTx, RowWorker};

use crate::engine::{Engine, Go, Ran};
use crate::link::Link;
use crate::publication::{OrderVersion, PubMsg, Publication};
use crate::spec::{MAX_TOTALS, RowSpec, SortSpec};

/// A blank value.
pub const BLANK: i64 = i64::MIN;

/// The sorted value's column.
pub const VALUE: u8 = 0;
/// The totaled amount's column.
pub const AMOUNT: u8 = 1;
/// The group's column (few distinct values: long runs of equal keys).
pub const GROUP: u8 = 2;
/// The text column: its first 8 bytes are the radix key, the rest the tie.
pub const NAME: u8 = 3;

/// The workloads' row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Row {
    /// The sorted value; [`BLANK`] for none.
    pub value: i64,
    /// A totaled amount.
    pub amount: i64,
    /// The group, which the query reads.
    pub group: u16,
    /// Text, zero-padded; all zero is blank.
    pub name: [u8; 16],
}

/// Keep the rows whose group is below this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Below(pub u16);

/// The workloads' spec: four columns, two totals (the amount, and the
/// value with blanks as 0).
#[derive(Clone, Copy, Debug, Default)]
pub struct Columns;

/// A signed value's order-preserving radix key.
#[must_use]
pub const fn signed_key(v: i64) -> u64 {
    (v as u64) ^ (1 << 63)
}

impl RowSpec for Columns {
    type Row = Row;
    type Proj = Row;
    type Query = Below;

    fn project(&self, row: &Row) -> Row {
        *row
    }

    fn sort_key(&self, p: &Row, col: u8) -> Option<u64> {
        match col {
            VALUE => (p.value != BLANK).then(|| signed_key(p.value)),
            AMOUNT => Some(signed_key(p.amount)),
            GROUP => Some(u64::from(p.group)),
            NAME => (p.name != [0; 16]).then(|| {
                let mut prefix = [0; 8];
                prefix.copy_from_slice(&p.name[..8]);
                u64::from_be_bytes(prefix)
            }),
            _ => None,
        }
    }

    fn tie(&self, a: &Row, b: &Row, col: u8) -> Ordering {
        if col == NAME {
            a.name[8..].cmp(&b.name[8..])
        } else {
            Ordering::Equal
        }
    }

    fn matches(&self, p: &Row, q: &Below) -> bool {
        p.group < q.0
    }

    fn totals_len(&self) -> u8 {
        2
    }

    fn totals(&self, p: &Row, out: &mut [i64; MAX_TOTALS]) {
        out[0] = p.amount;
        out[1] = if p.value == BLANK { 0 } else { p.value };
    }
}

/// A small seeded generator (xorshift64*).
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    /// A generator from `seed` (any value).
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    /// The next value.
    pub const fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A value below `n` (`n > 0`).
    pub const fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// A row: a value in ±500,000, an amount, a group below 64, a name of
    /// letters.
    pub fn row(&mut self) -> Row {
        let mut name = [0; 16];
        for b in &mut name {
            *b = b'a' + self.below(26) as u8;
        }
        Row {
            value: self.below(1_000_000) as i64 - 500_000,
            amount: self.below(100_000) as i64 - 20_000,
            group: self.below(64) as u16,
            name,
        }
    }
}

/// A row table and an engine on the calling thread, publishing into a
/// ring of 4 boxes, each applied at once.
pub struct Rig {
    /// The engine.
    pub engine: Engine<Columns>,
    /// The writers' end.
    pub tx: RowTableTx<Row>,
    /// The worker's end.
    pub rows: RowWorker<Row>,
    /// The keys, in insertion order.
    pub keys: Vec<u32>,
    /// The seeded generator.
    pub rng: Rng,
    boxes: [Box<Publication>; 4],
    next: usize,
    seq: u64,
    frees: Vec<u32>,
    writes: Vec<(u32, Row)>,
    _feed: RowFeed<Row>,
    _slots: RowSlots<Row>,
    _changes: Changes,
}

impl Rig {
    /// A rig with `n` rows from `make`, sorted by `sort`, published until
    /// all 4 boxes hold the order.
    ///
    /// # Panics
    ///
    /// If the table refuses the rows.
    #[must_use]
    pub fn new(n: usize, sort: SortSpec, mut make: impl FnMut(&mut Rng) -> Row) -> Self {
        let changes = Changes::new(64, || {});
        let max = u32::try_from(n.max(1)).expect("the rows fit a table");
        let table = RowTable::new(&changes, Capacity::new(max, max), 8);
        let mut rng = Rng::new(0x5EED_DA7A);
        let rows: Vec<Row> = (0..n).map(|_| make(&mut rng)).collect();
        let mut keys = Vec::with_capacity(n);
        table
            .tx
            .extend(&rows, &mut keys)
            .expect("room for the rows");
        let mut engine = Engine::new(Columns);
        engine.set_sort(sort);
        let mut rig = Self {
            engine,
            tx: table.tx,
            rows: table.worker,
            keys,
            rng,
            boxes: std::array::from_fn(|_| Box::default()),
            next: 0,
            seq: 0,
            frees: Vec::new(),
            writes: Vec::with_capacity(4_096),
            _feed: table.feed,
            _slots: table.slots,
            _changes: changes,
        };
        rig.engine.take(&mut rig.rows);
        rig.publish();
        rig.warm();
        rig
    }

    /// Publish until each of the 4 boxes holds the current order.
    pub fn warm(&mut self) {
        for _ in 0..4 {
            self.publish_forced();
        }
    }

    /// Run the engine to the end, then publish if anything changed: fill
    /// the next box, accept, apply at once and free the released keys.
    /// Returns whether it published.
    pub fn publish(&mut self) -> bool {
        while self.engine.run(&mut |_| Go::On) == Ran::Restart {}
        if !self.engine.changed() {
            return false;
        }
        self.fill();
        true
    }

    /// Fill the next box even if nothing changed.
    fn publish_forced(&mut self) {
        while self.engine.run(&mut |_| Go::On) == Ran::Restart {}
        self.fill();
    }

    fn fill(&mut self) {
        self.seq += 1;
        let at = self.next;
        self.next = (self.next + 1) % self.boxes.len();
        self.engine.fill(&mut self.boxes[at], self.seq);
        self.engine.accept(&mut self.frees);
        if !self.frees.is_empty() {
            let _ = self.rows.free(&self.frees);
            self.frees.clear();
        }
    }

    /// The box last filled.
    #[must_use]
    pub fn shown(&self) -> &Publication {
        &self.boxes[(self.next + self.boxes.len() - 1) % self.boxes.len()]
    }

    /// Forget which order version every box holds: each next fill copies.
    pub fn forget_boxes(&mut self) {
        for b in &mut self.boxes {
            b.version = OrderVersion::default();
        }
    }

    /// Write `k` random rows: `change` makes each new row from the old.
    ///
    /// # Panics
    ///
    /// If the table refuses the writes.
    pub fn write(&mut self, k: usize, mut change: impl FnMut(&mut Rng, Row) -> Row) {
        self.writes.clear();
        for _ in 0..k {
            let key = self.keys[self.rng.below(self.keys.len() as u64) as usize];
            let old = self.tx.get(key).expect("a live key");
            let new = change(&mut self.rng, old);
            self.writes.push((key, new));
        }
        self.tx.upsert_all(&self.writes).expect("live keys");
    }
}

impl std::fmt::Debug for Rig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rig")
            .field("engine", &self.engine)
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

/// The timing check's workloads, in report order.
pub const NAMES: &[&str] = &[
    "data/resort_100k",
    "data/merge_ticks_300_100k",
    "data/burst_3000_1m",
    "data/totals_only_1m",
];

/// What a frame does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Resort,
    Ticks(usize),
    TotalsOnly,
    Query,
    TieWorst,
}

/// One workload: a rig and its frame.
#[derive(Debug)]
pub struct Load {
    /// The rig.
    pub rig: Rig,
    kind: Kind,
    flip: bool,
}

impl Load {
    /// The workload `name` (a `data/` row id), or `None` for another name.
    #[must_use]
    pub fn new(name: &str) -> Option<Self> {
        const K: usize = 1_000;
        let (n, kind, sort) = match name {
            "data/resort_100k" => (100 * K, Kind::Resort, SortSpec::asc(VALUE)),
            "data/resort_1m" => (K * K, Kind::Resort, SortSpec::asc(VALUE)),
            "data/merge_ticks_300_100k" => (100 * K, Kind::Ticks(300), SortSpec::asc(VALUE)),
            "data/burst_3000_1m" => (K * K, Kind::Ticks(3_000), SortSpec::asc(VALUE)),
            "data/totals_only_1m" => (K * K, Kind::TotalsOnly, SortSpec::asc(VALUE)),
            "data/query_1m" => (K * K, Kind::Query, SortSpec::asc(VALUE)),
            "data/tie_worst_1m" => (K * K, Kind::TieWorst, SortSpec::asc(NAME)),
            _ => return None,
        };
        let rig = if kind == Kind::TieWorst {
            Rig::new(n, sort, |rng| {
                let mut row = rng.row();
                row.name[..8].copy_from_slice(b"prefix__");
                row
            })
        } else {
            Rig::new(n, sort, Rng::row)
        };
        Some(Self {
            rig,
            kind,
            flip: false,
        })
    }

    /// The frame's writes (untimed).
    pub fn prepare(&mut self) {
        match self.kind {
            Kind::Ticks(k) => self.rig.write(k, |rng, mut row| {
                row.value = rng.below(1_000_000) as i64 - 500_000;
                row
            }),
            Kind::TotalsOnly => self.rig.write(300, |rng, mut row| {
                row.amount = rng.below(100_000) as i64 - 20_000;
                row
            }),
            Kind::Resort | Kind::Query | Kind::TieWorst => {}
        }
    }

    /// The worker's step: take, the work, the order's rebuild and a box's
    /// fill. Returns whether it published.
    pub fn step(&mut self) -> bool {
        self.flip = !self.flip;
        let engine = &mut self.rig.engine;
        match self.kind {
            Kind::Resort => engine.set_sort(if self.flip {
                SortSpec::desc(VALUE)
            } else {
                SortSpec::asc(VALUE)
            }),
            Kind::TieWorst => engine.set_sort(if self.flip {
                SortSpec::desc(NAME)
            } else {
                SortSpec::asc(NAME)
            }),
            Kind::Query => engine.set_query(self.flip.then_some(Below(32))),
            Kind::Ticks(_) | Kind::TotalsOnly => {}
        }
        self.rig.engine.take(&mut self.rig.rows);
        self.rig.publish()
    }
}

/// The UI's apply alone ([`PubMsg::take_into`]).
///
/// Two boxes trade places through one event, each apply storing its
/// number. With `nudge`, a thread stands for the worker, parked in the row
/// table's wait, and it asked for a wake before each apply: each apply
/// then nudges the row table and unparks the thread, as on a table whose
/// rows keep changing.
pub struct TakeInto {
    msg: PubMsg,
    shown: Box<Publication>,
    link: Arc<Link>,
    seq: u64,
    worker: Option<Parked>,
    /// Dropped first: it closes the table, which ends the thread.
    feed: Option<RowFeed<Row>>,
    _slots: RowSlots<Row>,
    _changes: Changes,
}

/// A thread parked in a row table's wait.
struct Parked {
    /// The waits it began.
    waits: Arc<AtomicU64>,
    /// The nudges sent to it.
    nudges: u64,
    thread: JoinHandle<()>,
}

impl TakeInto {
    /// The two boxes, linked to a row table's nudge.
    #[must_use]
    pub fn new(nudge: bool) -> Self {
        let changes = Changes::new(64, || {});
        let table = RowTable::new(&changes, Capacity::new(16, 16), 1);
        let link = Arc::new(Link::new(Box::new(table.tx.clone())));
        let mut msg = PubMsg::default();
        msg.0.link = Some(Arc::clone(&link));
        let mut shown = Box::<Publication>::default();
        shown.link = Some(Arc::clone(&link));
        let mut rows = table.worker;
        let worker = nudge.then(|| {
            let waits = Arc::new(AtomicU64::new(0));
            let began = Arc::clone(&waits);
            let thread = std::thread::spawn(move || {
                loop {
                    began.fetch_add(1, atomic::Ordering::Release);
                    if !rows.wait() {
                        break;
                    }
                }
            });
            Parked {
                waits,
                nudges: 0,
                thread,
            }
        });
        Self {
            msg,
            shown,
            link,
            seq: 0,
            worker,
            feed: Some(table.feed),
            _slots: table.slots,
            _changes: changes,
        }
    }

    /// Before an apply (untimed): the worker is parked and asked for a
    /// wake. Nothing without the nudge.
    pub fn prepare(&mut self) {
        let Some(worker) = &mut self.worker else {
            return;
        };
        worker.nudges += 1;
        while worker.waits.load(atomic::Ordering::Acquire) < worker.nudges {
            std::hint::spin_loop();
        }
        // It is about to park: it has no more to do than take a lock.
        let parks = Instant::now();
        while parks.elapsed() < Duration::from_micros(20) {
            std::hint::spin_loop();
        }
        self.link.arm(self.link.applied());
    }

    /// One apply.
    pub fn step(&mut self) {
        self.seq += 1;
        self.msg.0.set_seq(self.seq);
        self.msg.take_into(&mut self.shown);
    }

    /// The nudges the applies sent.
    #[must_use]
    pub fn nudges(&self) -> u64 {
        self.link.nudges()
    }
}

impl Drop for TakeInto {
    fn drop(&mut self) {
        drop(self.feed.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.thread.join();
        }
    }
}

impl std::fmt::Debug for TakeInto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakeInto")
            .field("seq", &self.seq)
            .field("nudge", &self.worker.is_some())
            .finish_non_exhaustive()
    }
}
