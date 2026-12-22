//! The algorithm: a mirror of the rows by key, every live key in sort
//! order, the keys the query keeps in that order, and the totals over them.
//! The worker thread is a thin loop around it ([`crate::worker`]); tests
//! and benches drive it without the thread.
//!
//! - **The sort order** is: rows with a value first, by radix key (the
//!   spec's sort key, every bit flipped under [`Dir::Desc`]), then by the
//!   spec's tie (reversed under `Desc`), then by row key; then the blanks,
//!   by row key. Blanks are partitioned out while the pairs are gathered,
//!   so they sort last in both directions at the cost of a branch a row,
//!   and only rows with a value are radix-sorted. With no column, key
//!   order (highest first under `Desc`).
//! - **A full sort** (on a sort change) gathers every live key in key
//!   order, radix-sorts the pairs (stable, so equal radix keys keep key
//!   order; its passes follow the span of the values, [`crate::radix`])
//!   and sorts each run of equal radix keys by the tie. In key order
//!   there is nothing to sort.
//! - **Ticks are merged.** A changed key whose blank bit, radix key and tie
//!   (`tie(old, new) == Equal`) did not change keeps its place: O(1) and no
//!   merge. Keys that moved or entered leave the order in one compaction
//!   pass, are sorted among themselves and merged back: O(k log n)
//!   compares, the runs between them copied whole. When more than an
//!   eighth of the rows moved (the first load too), a full sort is
//!   cheaper and runs instead, unless the last one spent its time on ties.
//! - **Filter and totals.** A tick re-tests and re-totals only its row (the
//!   mirror holds the old projection until then). A query change re-tests
//!   every row in scratch and swaps the result in at the end.
//! - **Cancellation.** The caller is asked at points through the work
//!   ([`Point`]) whether newer commands wait ([`Go`]): a newer sort
//!   restarts a sort or a merge as a full sort, a newer query restarts only
//!   the filter. A query never cancels a sort, and a sort never throws a
//!   filter away: the filter ends first, since it is still wanted.
//! - **Publications.** The engine fills a [`Publication`] only when the
//!   order, a total, the sort changed or keys were released since the last
//!   accepted one; `released`, `reordered` and `refiltered` accumulate
//!   until one is.
//! - **The reordered flag** is about the keys in both the last accepted
//!   order and the next: each key notes whether it was in the accepted
//!   one. A sort change sets the flag; so does a key in it that moves while
//!   the query keeps it, or that comes back into the query after moving
//!   while out of it. An insert, a remove, a key that leaves for good and
//!   a query change do not.
//! - **The refiltered flag** says that a newer query made the order: a view
//!   that was over rows it left out has nothing to go by there.
//!
//! Every list is indexed by key and grows with the highest key, on the
//! caller's thread; at a fixed key count nothing allocates once a take as
//! large as the largest has been seen.

use std::cmp::Ordering;
use std::sync::atomic::{self, AtomicU64};

use kui_core::cells::RowWorker;

use crate::merge;
use crate::publication::{OrderVersion, Publication};
use crate::radix::{self, Pair, RADIX_MIN};
use crate::spec::{Dir, MAX_TOTALS, RowSpec, SortSpec};

/// The key is live (its last take gave a row).
const LIVE: u8 = 1;
/// The query keeps it.
const PASS: u8 = 1 << 1;
/// Its sort key is blank.
const BLANK: u8 = 1 << 2;
/// It waits in the moved list to be merged back.
const MOVING: u8 = 1 << 3;
/// The query being applied keeps it (a re-filter's scratch).
const NEXT: u8 = 1 << 4;
/// It is in the order of the last accepted publication.
const SENT: u8 = 1 << 5;
/// Its `PASS` changed since the last accepted publication: it is in the
/// flipped list, for `SENT` to follow `PASS` at the next accept.
const FLIP: u8 = 1 << 6;
/// It moved while in the accepted order but out of the query: coming back
/// into the query sets the reordered flag.
const AWAY: u8 = 1 << 7;

/// Rows between two checks of a re-filter.
const FILTER_CHECK: usize = 4_096;
/// Pairs between two checks of the tie pass.
const TIE_CHECK: usize = 4_096;

/// A merge takes at most one moved key in this many rows; past it, a full
/// sort is cheaper. Measured in cycles at 10,000 to 1,000,000 rows: the two
/// cross near an eighth when few rows share a radix key. When the tie sorts
/// most of them, a full sort costs up to 10 times more and a merge is
/// cheaper up to about half the rows: then any merge is taken.
const MERGE_PART: usize = 8;

/// The engines made so far in this process: each one's number, so that a
/// box says whose order it holds.
static ENGINES: AtomicU64 = AtomicU64::new(0);

/// Where the engine asks its caller whether to go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    /// A full sort gathered its pairs.
    Gather,
    /// A radix pass ended.
    RadixPass,
    /// The tie pass went through another 4,096 rows or so.
    TiePass,
    /// A merge ended a phase (compaction, the moved keys' sort).
    MergePhase,
    /// The sort or merge is done and the filter is next.
    Boundary,
    /// A re-filter tested another 4,096 rows.
    Filter,
}

/// The caller's answer at a [`Point`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Go {
    /// Nothing newer: go on.
    On,
    /// A newer sort waits: a sort or a merge restarts (as a full sort), and
    /// a filter ends first.
    Sort,
    /// A newer query waits: only a filter restarts.
    Query,
    /// A newer sort and a newer query wait: all work restarts.
    Both,
    /// Stop now (the worker is ending).
    Stop,
}

/// How [`Engine::run`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ran {
    /// Every pending piece of work is done.
    Done,
    /// A newer command cancelled work: read the commands and run again.
    Restart,
    /// The caller said [`Go::Stop`].
    Stopped,
}

/// What the engine has done, counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Full sorts started.
    pub full_sorts: u64,
    /// Merges of moved keys started.
    pub merges: u64,
    /// Re-filters started.
    pub filters: u64,
    /// Pieces of work a newer command cancelled.
    pub restarts: u64,
    /// Fills that copied the order into a box (the rest found it there).
    pub order_copies: u64,
    /// Publications accepted ([`Engine::accept`]).
    pub publications: u64,
    /// Runs that ended with a publication due after new changes: a
    /// publication attempt each.
    pub readies: u64,
}

/// The worker's algorithm over one row set, drivable without the thread.
pub struct Engine<S: RowSpec> {
    spec: S,
    /// Per key: the projection, the radix key and the flags.
    proj: Vec<S::Proj>,
    rkey: Vec<u64>,
    flags: Vec<u8>,
    /// The sort and the query the work moves towards.
    sort: SortSpec,
    query: Option<S::Query>,
    totals_len: usize,
    /// Every live key in sort order (as of the last finished sort or merge).
    sorted: Vec<u32>,
    /// The keys the query keeps, in sort order.
    order: Vec<u32>,
    /// The order's version: bumped whenever it is rebuilt.
    version: OrderVersion,
    totals: [i128; MAX_TOTALS],
    /// Work owed.
    need_full: bool,
    /// The last full sort's tie sorted more than half of its pairs.
    tied: bool,
    need_filter: bool,
    moved: Vec<u32>,
    removed: usize,
    order_dirty: bool,
    /// Changes since the last run ended.
    fresh: bool,
    /// Since the last accepted publication.
    released: Vec<u32>,
    reordered: bool,
    refiltered: bool,
    /// Keys whose `PASS` changed (each once, by `FLIP`).
    flipped: Vec<u32>,
    /// The last accepted publication.
    sent_version: OrderVersion,
    sent_totals: [i128; MAX_TOTALS],
    sent_sort: SortSpec,
    /// Scratch.
    pairs: Vec<Pair>,
    pairs_tmp: Vec<Pair>,
    counts: Vec<u32>,
    blanks: Vec<u32>,
    keys_tmp: Vec<u32>,
    stats: Stats,
}

impl<S: RowSpec> Engine<S> {
    /// An engine for `spec`, in key order, with no query.
    ///
    /// # Panics
    ///
    /// If `spec.totals_len()` is past [`MAX_TOTALS`].
    #[must_use]
    pub fn new(spec: S) -> Self {
        let totals_len = usize::from(spec.totals_len());
        assert!(
            totals_len <= MAX_TOTALS,
            "a spec totals at most {MAX_TOTALS} columns"
        );
        let version = OrderVersion {
            engine: ENGINES.fetch_add(1, atomic::Ordering::Relaxed) + 1,
            rebuild: 0,
        };
        Self {
            spec,
            proj: Vec::new(),
            rkey: Vec::new(),
            flags: Vec::new(),
            sort: SortSpec::KEYS,
            query: None,
            totals_len,
            sorted: Vec::new(),
            order: Vec::new(),
            version,
            totals: [0; MAX_TOTALS],
            need_full: false,
            tied: false,
            need_filter: false,
            moved: Vec::new(),
            removed: 0,
            order_dirty: false,
            fresh: false,
            released: Vec::new(),
            // The UI may still show another engine's box: whatever it holds,
            // the first order has nothing to do with it.
            reordered: true,
            refiltered: false,
            flipped: Vec::new(),
            // The UI's default box holds the empty order already.
            sent_version: version,
            sent_totals: [0; MAX_TOTALS],
            sent_sort: SortSpec::KEYS,
            pairs: Vec::new(),
            pairs_tmp: Vec::new(),
            counts: Vec::new(),
            blanks: Vec::new(),
            keys_tmp: Vec::new(),
            stats: Stats::default(),
        }
    }

    /// The spec.
    #[must_use]
    pub const fn spec(&self) -> &S {
        &self.spec
    }

    /// Mirror every key written since the last take ([`RowWorker::take`]).
    /// Returns how many keys.
    pub fn take(&mut self, rows: &mut RowWorker<S::Row>) -> usize {
        rows.take(|key, row| self.ingest(key, row))
    }

    /// Sort by `sort` from now on: a full sort at the next run, unless it
    /// is the sort the engine has.
    pub fn set_sort(&mut self, sort: SortSpec) {
        if sort != self.sort {
            self.sort = sort;
            self.need_full = true;
            self.fresh = true;
            // Even back to the accepted sort: a tick in between was judged
            // under the other one.
            self.reordered = true;
        }
    }

    /// Keep the rows `query` matches (all with `None`) from now on: a
    /// re-filter at the next run, unless it is the query the engine has.
    pub fn set_query(&mut self, query: Option<S::Query>) {
        if query != self.query {
            self.query = query;
            self.need_filter = true;
            self.fresh = true;
        }
    }

    /// Whether work is owed: a sort, a merge or a filter.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.need_full || self.need_filter || !self.moved.is_empty() || self.removed > 0
    }

    /// Do the work owed, asking `check` at each [`Point`] whether to go on.
    pub fn run(&mut self, check: &mut impl FnMut(Point) -> Go) -> Ran {
        let many = self.moved.len() > self.sorted.len() / MERGE_PART;
        if many && (!self.tied || self.sorted.is_empty()) {
            // Owed until it ends: it clears the moved list at its start, so
            // a run that a newer sort cancels could not merge them later.
            self.need_full = true;
        }
        let sorted = if self.need_full {
            self.full_sort(check)
        } else if !self.moved.is_empty() || self.removed > 0 {
            self.merge(check)
        } else {
            Ok(())
        };
        if let Err(ran) = sorted {
            return self.halted(ran);
        }
        if self.need_filter {
            match check(Point::Boundary) {
                Go::On => {}
                Go::Stop => return Ran::Stopped,
                Go::Sort | Go::Query | Go::Both => return self.halted(Ran::Restart),
            }
            if let Err(ran) = self.refilter(check) {
                return self.halted(ran);
            }
        }
        if self.order_dirty {
            self.order.clear();
            if self.query.is_none() {
                // Every live key passes.
                self.order.extend_from_slice(&self.sorted);
            } else {
                let (sorted, flags) = (&self.sorted, &self.flags);
                let kept = |&key: &u32| flags[key as usize] & PASS != 0;
                self.order.extend(sorted.iter().copied().filter(kept));
            }
            self.version.rebuild += 1;
            self.order_dirty = false;
        }
        if std::mem::take(&mut self.fresh) && self.changed() {
            self.stats.readies += 1;
        }
        Ran::Done
    }

    /// Whether a publication now would differ from the last accepted one:
    /// the order, a total or the sort changed, or keys were released.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.version != self.sent_version
            || self.totals != self.sent_totals
            || self.sort != self.sent_sort
            || !self.released.is_empty()
    }

    /// Fill `out` as publication `seq`: the order and its inverse only if
    /// the box does not hold this version of them already.
    pub fn fill(&mut self, out: &mut Publication, seq: u64) {
        if out.hold_order(&self.order, self.version, self.flags.len()) {
            self.stats.order_copies += 1;
        }
        out.hold_rest(
            &self.totals,
            self.sort,
            (self.reordered, self.refiltered),
            &self.released,
            seq,
        );
    }

    /// The last fill was pushed: start accumulating afresh. The released
    /// keys it carried move into `released` (cleared first), for the caller
    /// to free once the UI applied that publication.
    pub fn accept(&mut self, released: &mut Vec<u32>) {
        self.sent_version = self.version;
        self.sent_totals = self.totals;
        self.sent_sort = self.sort;
        self.reordered = false;
        self.refiltered = false;
        for &key in &self.flipped {
            let f = &mut self.flags[key as usize];
            *f = (*f & !(SENT | FLIP | AWAY)) | flag(*f & PASS != 0, SENT);
        }
        self.flipped.clear();
        released.clear();
        std::mem::swap(&mut self.released, released);
        self.stats.publications += 1;
    }

    /// The keys the query keeps, in order (as of the last run).
    #[must_use]
    pub fn order(&self) -> &[u32] {
        &self.order
    }

    /// The totals over the kept rows (as of the last run).
    #[must_use]
    pub const fn totals(&self) -> &[i128; MAX_TOTALS] {
        &self.totals
    }

    /// The sort the engine moves towards.
    #[must_use]
    pub const fn sort(&self) -> SortSpec {
        self.sort
    }

    /// The query the engine moves towards.
    #[must_use]
    pub const fn query(&self) -> Option<&S::Query> {
        self.query.as_ref()
    }

    /// Whether `key` is live in the mirror.
    #[must_use]
    pub fn is_live(&self, key: u32) -> bool {
        self.flags.get(key as usize).is_some_and(|f| f & LIVE != 0)
    }

    /// How many keys the mirror covers (the highest seen, plus one).
    #[must_use]
    pub fn keys(&self) -> usize {
        self.flags.len()
    }

    /// The keys released since the last accepted publication.
    #[must_use]
    pub fn released(&self) -> &[u32] {
        &self.released
    }

    /// What the engine has done.
    #[must_use]
    pub const fn stats(&self) -> Stats {
        self.stats
    }

    /// Mirror one key from a take: its row, or `None` if it was removed.
    pub(crate) fn ingest(&mut self, key: u32, row: Option<&S::Row>) {
        self.fresh = true;
        let at = key as usize;
        let Some(row) = row else {
            if self.flags.get(at).is_some_and(|f| f & LIVE != 0) {
                if self.flags[at] & PASS != 0 {
                    let old = self.proj[at];
                    self.add_totals(&old, -1);
                    self.order_dirty = true;
                }
                self.flags[at] = 0;
                self.removed += 1;
            }
            // One the engine never saw live too, though no publication held
            // it: the app may have selected the row it had just added, and
            // the UI drops a key from its selection only when it is told.
            self.released.push(key);
            return;
        };
        let p = self.spec.project(row);
        let (blank, rk) = self.radix_of(key, &p);
        let pass = self.passes(&p);
        if at >= self.flags.len() {
            self.grow(at + 1, p);
        }
        let f = self.flags[at];
        let now = flag(pass, PASS) | flag(blank, BLANK);
        if f & LIVE == 0 {
            self.proj[at] = p;
            self.rkey[at] = rk;
            self.flags[at] = LIVE | now;
            if pass {
                self.add_totals(&p, 1);
                self.order_dirty = true;
                self.pass_changed(key, true);
            }
            self.mark_moving(key);
            return;
        }
        let old = self.proj[at];
        let was_pass = f & PASS != 0;
        let same_place = (f & BLANK != 0) == blank
            && (blank || (rk == self.rkey[at] && self.tie_of(&old, &p) == Ordering::Equal));
        if was_pass {
            self.add_totals(&old, -1);
        }
        if pass {
            self.add_totals(&p, 1);
        }
        self.proj[at] = p;
        self.rkey[at] = rk;
        self.flags[at] = (f & !(PASS | BLANK)) | now;
        if !same_place {
            self.mark_moving(key);
            if f & SENT != 0 {
                if pass {
                    self.reordered = true;
                } else {
                    self.flags[at] |= AWAY;
                }
            }
            if was_pass || pass {
                self.order_dirty = true;
            }
        } else if was_pass != pass {
            self.order_dirty = true;
        }
        if was_pass != pass {
            self.pass_changed(key, pass);
        }
    }

    /// Note that `key`'s `PASS` is now `pass`: list it for the next accept
    /// and, if it comes back into the query after moving while out of it,
    /// set the reordered flag.
    fn pass_changed(&mut self, key: u32, pass: bool) {
        let f = &mut self.flags[key as usize];
        if *f & FLIP == 0 {
            *f |= FLIP;
            self.flipped.push(key);
        }
        if pass && *f & (SENT | AWAY) == SENT | AWAY {
            self.reordered = true;
        }
    }

    /// A blank flag and the radix key of `p` under the current sort.
    fn radix_of(&self, key: u32, p: &S::Proj) -> (bool, u64) {
        let rk = match self.sort.col {
            None => u64::from(key),
            Some(col) => match self.spec.sort_key(p, col) {
                Some(rk) => rk,
                None => return (true, 0),
            },
        };
        (false, if self.sort.is_desc() { !rk } else { rk })
    }

    /// The spec's tie of `a` and `b` under the current sort, reversed under
    /// `Desc`; `Equal` in key order.
    fn tie_of(&self, a: &S::Proj, b: &S::Proj) -> Ordering {
        tie(&self.spec, self.sort, a, b)
    }

    fn passes(&self, p: &S::Proj) -> bool {
        self.query.as_ref().is_none_or(|q| self.spec.matches(p, q))
    }

    /// Add `p`'s part of the totals, `sign` times.
    fn add_totals(&mut self, p: &S::Proj, sign: i128) {
        if self.totals_len == 0 {
            return;
        }
        let mut part = [0; MAX_TOTALS];
        self.spec.totals(p, &mut part);
        for (sum, &v) in self.totals[..self.totals_len].iter_mut().zip(&part) {
            *sum += sign * i128::from(v);
        }
    }

    fn mark_moving(&mut self, key: u32) {
        let f = &mut self.flags[key as usize];
        if *f & MOVING == 0 {
            *f |= MOVING;
            self.moved.push(key);
        }
    }

    /// Cover keys up to `len`, filling with `fill` (not live).
    #[cold]
    fn grow(&mut self, len: usize, fill: S::Proj) {
        self.proj.resize(len, fill);
        self.rkey.resize(len, 0);
        self.flags.resize(len, 0);
        // A key is listed at most once: the list never grows past this.
        self.flipped.reserve(len - self.flipped.len());
    }

    /// Count a cancel, and return how the run ended.
    fn halted(&mut self, ran: Ran) -> Ran {
        if ran == Ran::Restart {
            self.stats.restarts += 1;
        }
        ran
    }

    /// Sort every live key afresh under the current sort.
    fn full_sort(&mut self, check: &mut impl FnMut(Point) -> Go) -> Result<(), Ran> {
        self.stats.full_sorts += 1;
        self.pairs.clear();
        self.blanks.clear();
        for at in 0..self.flags.len() {
            let f = self.flags[at];
            if f & LIVE == 0 {
                continue;
            }
            let key = at as u32;
            let (blank, rk) = self.radix_of(key, &self.proj[at]);
            self.rkey[at] = rk;
            self.flags[at] = (f & !(BLANK | MOVING)) | flag(blank, BLANK);
            if blank {
                self.blanks.push(key);
            } else {
                self.pairs.push(Pair { rk, key });
            }
        }
        self.moved.clear();
        self.removed = 0;
        sorting(check(Point::Gather))?;
        let by_tie = sort_pairs(
            &self.spec,
            self.sort,
            &self.proj,
            &mut self.pairs,
            &mut self.pairs_tmp,
            &mut self.counts,
            check,
        )?;
        self.tied = by_tie > self.pairs.len() / 2;
        // The rows with a value, then the blanks: last in both directions.
        self.keys_tmp.clear();
        self.keys_tmp.extend(self.pairs.iter().map(|pair| pair.key));
        self.keys_tmp.extend_from_slice(&self.blanks);
        std::mem::swap(&mut self.sorted, &mut self.keys_tmp);
        self.need_full = false;
        self.order_dirty = true;
        Ok(())
    }

    /// Take the moved and removed keys out of the order, and merge the
    /// moved ones back in their new places.
    fn merge(&mut self, check: &mut impl FnMut(Point) -> Go) -> Result<(), Ran> {
        self.stats.merges += 1;
        let cancelled = |go: Go, need_full: &mut bool| {
            let result = sorting(go);
            if result.is_err() {
                // The mirror is ahead of `sorted`: only a full sort catches up.
                *need_full = true;
            }
            result
        };
        self.keys_tmp.clear();
        for &key in &self.sorted {
            let f = self.flags[key as usize];
            if f & LIVE != 0 && f & MOVING == 0 {
                self.keys_tmp.push(key);
            }
        }
        if self.moved.is_empty() {
            // Only removes.
            std::mem::swap(&mut self.sorted, &mut self.keys_tmp);
            self.removed = 0;
            return Ok(());
        }
        cancelled(check(Point::MergePhase), &mut self.need_full)?;
        // A take reports keys in key order; keep the moved list so even if
        // it spans takes, as the radix path's stability needs.
        if !self.moved.is_sorted() {
            self.moved.sort_unstable();
        }
        self.pairs.clear();
        self.blanks.clear();
        // Sized by the moved list's capacity, which grows only with it: the
        // scratch does not grow on its own as the count of distinct keys
        // or the share of blanks varies from take to take.
        self.pairs.reserve(self.moved.capacity());
        self.blanks.reserve(self.moved.capacity());
        for &key in &self.moved {
            let f = &mut self.flags[key as usize];
            if *f & (LIVE | MOVING) != LIVE | MOVING {
                continue;
            }
            *f &= !MOVING;
            if *f & BLANK != 0 {
                self.blanks.push(key);
            } else {
                self.pairs.push(Pair {
                    rk: self.rkey[key as usize],
                    key,
                });
            }
        }
        self.moved.clear();
        if let Err(ran) = sort_pairs(
            &self.spec,
            self.sort,
            &self.proj,
            &mut self.pairs,
            &mut self.pairs_tmp,
            &mut self.counts,
            check,
        ) {
            self.need_full = true;
            return Err(ran);
        }
        cancelled(check(Point::MergePhase), &mut self.need_full)?;
        // The moved keys in their order: with a value, then blank.
        let start = self.blanks.len();
        self.blanks.extend(self.pairs.iter().map(|pair| pair.key));
        self.blanks.rotate_left(start);
        self.sorted.clear();
        let (spec, sort) = (&self.spec, self.sort);
        let (flags, rkey, proj) = (&self.flags, &self.rkey, &self.proj);
        merge::merge_into(
            &self.keys_tmp,
            &self.blanks,
            &mut self.sorted,
            &mut |&x, &y| place(spec, sort, flags, rkey, proj, x, y),
        );
        self.removed = 0;
        Ok(())
    }

    /// Test every live row against the query in scratch, then swap the
    /// result in. A newer sort met on the way restarts the run only once
    /// that is done: the filter is still wanted, and the sort reads none of
    /// it.
    fn refilter(&mut self, check: &mut impl FnMut(Point) -> Go) -> Result<(), Ran> {
        self.stats.filters += 1;
        let mut sums = [0_i128; MAX_TOTALS];
        let mut sort_waits = false;
        for at in 0..self.flags.len() {
            if at % FILTER_CHECK == FILTER_CHECK - 1 {
                match check(Point::Filter) {
                    Go::On => {}
                    Go::Sort => sort_waits = true,
                    Go::Stop => return Err(Ran::Stopped),
                    Go::Query | Go::Both => return Err(Ran::Restart),
                }
            }
            let f = self.flags[at];
            if f & LIVE == 0 {
                continue;
            }
            let p = &self.proj[at];
            let pass = self.query.as_ref().is_none_or(|q| self.spec.matches(p, q));
            self.flags[at] = (f & !NEXT) | flag(pass, NEXT);
            if pass && self.totals_len > 0 {
                let mut part = [0; MAX_TOTALS];
                self.spec.totals(p, &mut part);
                for (sum, &v) in sums[..self.totals_len].iter_mut().zip(&part) {
                    *sum += i128::from(v);
                }
            }
        }
        for at in 0..self.flags.len() {
            let f = self.flags[at];
            if f & LIVE == 0 {
                continue;
            }
            let pass = f & NEXT != 0;
            self.flags[at] = (f & !PASS) | flag(pass, PASS);
            if pass != (f & PASS != 0) {
                self.pass_changed(at as u32, pass);
            }
        }
        self.totals = sums;
        self.need_filter = false;
        self.refiltered = true;
        self.order_dirty = true;
        if sort_waits {
            return Err(Ran::Restart);
        }
        Ok(())
    }
}

impl<S: RowSpec> std::fmt::Debug for Engine<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("keys", &self.flags.len())
            .field("count", &self.order.len())
            .field("sort", &self.sort)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

/// `bit` if `on`.
const fn flag(on: bool, bit: u8) -> u8 {
    if on { bit } else { 0 }
}

/// What a sort or a merge does with an answer: a query waits for the sort
/// to finish; a newer sort restarts it.
fn sorting(go: Go) -> Result<(), Ran> {
    match go {
        Go::On | Go::Query => Ok(()),
        Go::Sort | Go::Both => Err(Ran::Restart),
        Go::Stop => Err(Ran::Stopped),
    }
}

/// The spec's tie of `a` and `b` under `sort`, reversed under `Desc`;
/// `Equal` in key order.
fn tie<S: RowSpec>(spec: &S, sort: SortSpec, a: &S::Proj, b: &S::Proj) -> Ordering {
    let Some(col) = sort.col else {
        return Ordering::Equal;
    };
    let order = spec.tie(a, b, col);
    match sort.dir {
        Dir::Asc => order,
        Dir::Desc => order.reverse(),
    }
}

/// The order of keys `x` and `y`: rows with a value by radix key, tie and
/// key, then blanks by key.
fn place<S: RowSpec>(
    spec: &S,
    sort: SortSpec,
    flags: &[u8],
    rkey: &[u64],
    proj: &[S::Proj],
    x: u32,
    y: u32,
) -> Ordering {
    let (xi, yi) = (x as usize, y as usize);
    match (flags[xi] & BLANK != 0, flags[yi] & BLANK != 0) {
        (false, false) => rkey[xi]
            .cmp(&rkey[yi])
            .then_with(|| tie(spec, sort, &proj[xi], &proj[yi]))
            .then(x.cmp(&y)),
        (false, true) => Ordering::Less,
        (true, false) => Ordering::Greater,
        (true, true) => x.cmp(&y),
    }
}

/// Sort `pairs` (in key order on entry) by radix key, then the tie, then
/// key: a comparison sort for a few, else the radix sort, then a stable sort
/// of each run of equal radix keys by the tie. Asks `check` after each
/// pass, and through the tie pass. Returns how many pairs the radix sort
/// left for the tie to sort (runs already in order cost a look).
fn sort_pairs<S: RowSpec>(
    spec: &S,
    sort: SortSpec,
    proj: &[S::Proj],
    pairs: &mut Vec<Pair>,
    tmp: &mut Vec<Pair>,
    counts: &mut Vec<u32>,
    check: &mut impl FnMut(Point) -> Go,
) -> Result<usize, Ran> {
    if sort.col.is_none() {
        // The radix key is the key (flipped under `Desc`).
        if sort.is_desc() {
            pairs.reverse();
        }
        return Ok(0);
    }
    let mut by_tie =
        |a: &Pair, b: &Pair| tie(spec, sort, &proj[a.key as usize], &proj[b.key as usize]);
    if pairs.len() < RADIX_MIN {
        pairs.sort_unstable_by(|a, b| {
            let by_rk = a.rk.cmp(&b.rk);
            by_rk.then_with(|| by_tie(a, b)).then(a.key.cmp(&b.key))
        });
        return Ok(0);
    }
    let mut halt = Ok(0);
    let mut go = |point| match sorting(check(point)) {
        Ok(()) => true,
        Err(ran) => {
            halt = Err(ran);
            false
        }
    };
    if !radix::sort(pairs, tmp, counts, &mut || go(Point::RadixPass)) {
        return halt;
    }
    tmp.resize(pairs.len(), Pair::default());
    let (n, mut start, mut since, mut tied) = (pairs.len(), 0, 0, 0);
    while start < n {
        let rk = pairs[start].rk;
        let mut end = start + 1;
        while end < n && pairs[end].rk == rk {
            end += 1;
        }
        let run = &mut pairs[start..end];
        if run.len() > 1 && !merge::is_sorted_by(run, &mut by_tie) {
            tied += run.len();
            if !merge::sort_by(run, &mut tmp[start..end], &mut by_tie, &mut || {
                go(Point::TiePass)
            }) {
                return halt;
            }
        }
        since += end - start;
        if since >= TIE_CHECK {
            since = 0;
            if !go(Point::TiePass) {
                return halt;
            }
        }
        start = end;
    }
    Ok(tied)
}
