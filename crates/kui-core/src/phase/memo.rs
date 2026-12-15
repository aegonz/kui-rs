//! Memos: derived values, read like cells, computed when read and kept
//! until an input changes (ADR-048 §4; the S5 design note's §4).
//!
//! A memo ([`Memo`]) is made with its state ([`super::StateCx::memo`])
//! from a function of the state, and read with [`super::Rd::memo`]. Its
//! source id comes from the locals' allocator and is freed with the state,
//! as its slot is. Its reads are its inputs: in the edges a memo is a
//! reader kind of its own, whose reverse entries carry the lane `MEMO` and
//! name its slot, so it is a source to its readers and a reader to its
//! inputs.
//!
//! **Pushed marks, pulled values.** Propagation flags and never computes:
//! a changed source makes each memo that reads it Stale, and each newly
//! flagged memo's readers are flagged in turn, a memo Check and a node
//! lane check-dirty (its lane bit, and a check flag beside it). The walk
//! stops at a memo already flagged, so a cycle cannot hang it, and a
//! flagged memo's value moves aside for the compare. A definite mark of a
//! lane clears its check flag.
//!
//! **Validation** ([`Memos::validate`]) runs where a value is wanted: a
//! read of the memo, a node popped with check dirt alone (it validates the
//! memos it read in that lane, and runs only if one changed), and a
//! boundary, for check dirt on a lane already run (deferred only if a
//! memo changed). A Check memo validates its memo inputs in read order and
//! is clean if none changed; a Stale one recomputes, and a result equal to
//! the old value is dropped and the old one kept (backdating), so none of
//! its readers runs. An unequal one marks the memo changed and queues its
//! upgrade walk, which runs when the reader call returns, before the next
//! pop: each node reader still check-dirty becomes definitely dirty, and
//! each flagged memo reader Stale. Until that walk, a Check memo that
//! reads a changed memo recomputes, and a reader that validates it runs.
//!
//! **Inside a reader call** a memo is interior-mutable: its value a
//! `OnceCell`, its flags a `Cell`. A recompute logs its reads in a buffer
//! from the log pool, which keeps its capacity. The memos' commits wait
//! for the call to return and are made whatever became of the reader, an
//! unmount included, before the reader's own, so the summary push-down
//! sees the memo's list. An identical list writes nothing, so a memo over
//! a ticking source writes no edge.
//!
//! No versions and no durability tiers: marks are pushed, so a memo whose
//! inputs did not change is never validated again, and a backdated one
//! marks nothing.

use std::any::Any;
use std::cell::{Cell, OnceCell, RefCell};
use std::fmt;
use std::marker::PhantomData;

use super::cx::{Log, Rd};
use super::edges::Edges;
use super::lane;
use super::pool::{self, Beside, Pool};
use super::state::{StateId, StateKey, States};
use crate::cells::Rows;
use crate::handle::{Handle, Slab};
use crate::node::{NodeId, NodeTable};
use crate::visits::Visits;

/// A memo: a value derived from cells, kept until an input changes.
///
/// It is computed by a function of its state when read, `Copy`, made with
/// its state ([`super::StateCx::memo`]) and read in a phase with
/// [`super::Rd::memo`], which records an edge as a cell read does.
pub struct Memo<T> {
    key: MemoKey,
    src: u32,
    value: PhantomData<fn() -> T>,
}

impl<T> Clone for Memo<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Memo<T> {}

impl<T> PartialEq for Memo<T> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}

impl<T> Eq for Memo<T> {}

impl<T> fmt::Debug for Memo<T> {
    /// Its source id only: printing the value would read it untracked.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Memo({})", self.src)
    }
}

impl<T> Memo<T> {
    /// Its source id: what its readers' edges name, as a local's
    /// [`crate::cells::Local::src`] is.
    #[must_use]
    pub const fn src(&self) -> u32 {
        self.src
    }

    pub(crate) const fn key(&self) -> MemoKey {
        self.key
    }
}

/// A memo's slot.
pub(crate) type MemoKey = Handle<Slot>;

/// A planted memo bug (`mutants`), for the oracle's and the floors' tests
/// ([`super::Phases::plant_memos`]).
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoMutant {
    /// Every recompute is taken as equal: the old value stays, and no
    /// reader runs.
    BackdateAlways,
    /// The upgrade walk passes the node readers by: a second check-dirty
    /// reader of a memo that changed finds it clean and is skipped
    /// (the hole the upgrade walk closes).
    SkipCheck,
}

/// A memo's level: clean, its memo inputs to validate, to recompute, or
/// never computed.
const CLEAN: u8 = 0;
pub(crate) const CHECK: u8 = 1;
pub(crate) const STALE: u8 = 2;
const NEW: u8 = 3;
const LEVEL: u8 = 0b11;
/// A validation of the memo is running: another one is a cycle.
const RUNNING: u8 = 1 << 2;
/// The memo's value changed since its readers last ran, and its upgrade
/// walk waits.
const CHANGED: u8 = 1 << 3;

/// A memo's slot: its source id, flags, memo inputs (of its last compute,
/// in read order), state and value.
pub(crate) struct Slot {
    src: u32,
    flag: Cell<u8>,
    inputs: Vec<MemoKey>,
    state: Option<StateKey>,
    cache: Box<dyn Compute>,
}

/// What a compute found against the value set aside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// No value before: the memo's first.
    First,
    /// Equal to the old value, which stays.
    Equal,
    /// A new value.
    Changed,
}

/// What a memo computes in: the window, shared, and the reader it is
/// computed for.
#[derive(Clone, Copy)]
pub(crate) struct Env<'f> {
    pub(crate) rows: &'f Rows,
    pub(crate) states: &'f States,
    pub(crate) memos: &'f Memos,
    pub(crate) node: NodeId,
}

/// A memo's function and value, whatever its types.
trait Compute: Any + Send {
    /// Compute, logging the reads in `log`, against the value set aside;
    /// with `always_equal`, keep the old one whatever the result.
    fn compute(&self, env: Env<'_>, state: StateKey, log: &Log, always_equal: bool) -> Outcome;
    /// Set the value aside for the next compute's compare.
    fn stash(&mut self);
    /// Take the value set aside back: its inputs did not change.
    fn restore(&self);
    /// Whether a fresh compute equals the value.
    fn recheck(&self, env: Env<'_>, state: StateKey, log: &Log) -> bool;
    /// The value's cell, a `OnceCell<T>`.
    fn value(&self) -> &dyn Any;
}

struct Cache<S, T> {
    f: fn(&Rd<'_, lane::Memo>, StateId<S>) -> T,
    value: OnceCell<T>,
    old: Cell<Option<T>>,
}

/// A memo's inputs: the list stays with its box for the next memo of the
/// type, which reads about as many.
impl Beside for Vec<MemoKey> {
    fn heap(&self) -> usize {
        self.capacity() * size_of::<MemoKey>()
    }
}

/// In an array of one, as the pool keeps it ([`super::pool`]).
impl<S: Send + 'static, T: PartialEq + Send + 'static> Compute for [Cache<S, T>; 1] {
    fn compute(&self, env: Env<'_>, state: StateKey, log: &Log, always_equal: bool) -> Outcome {
        let [cache] = self;
        let fresh = (cache.f)(&Rd::for_memo(env, log), StateId::from_key(state));
        let (value, outcome) = match cache.old.take() {
            None => (fresh, Outcome::First),
            Some(old) if always_equal || old == fresh => (old, Outcome::Equal),
            Some(_) => (fresh, Outcome::Changed),
        };
        assert!(
            cache.value.set(value).is_ok(),
            "a memo computes only while its value is set aside"
        );
        outcome
    }

    fn stash(&mut self) {
        let [cache] = self;
        if let Some(value) = cache.value.take() {
            *cache.old.get_mut() = Some(value);
        }
    }

    fn restore(&self) {
        let [cache] = self;
        if let Some(old) = cache.old.take() {
            // The value is aside whenever the memo is flagged.
            let _ = cache.value.set(old);
        }
    }

    fn recheck(&self, env: Env<'_>, state: StateKey, log: &Log) -> bool {
        let [cache] = self;
        let fresh = (cache.f)(&Rd::for_memo(env, log), StateId::from_key(state));
        cache.value.get() == Some(&fresh)
    }

    fn value(&self) -> &dyn Any {
        &self[0].value
    }
}

/// A recompute's read list, waiting for the reader call to return: its
/// tail in [`Memos::tails`].
#[derive(Debug, Clone, Copy)]
struct Commit {
    key: MemoKey,
    start: u32,
    len: u32,
}

/// A window's memos: their slots, by key and by source id, and the
/// scratch their validations and propagation keep (each list keeps its
/// capacity). See the module doc.
pub(crate) struct Memos {
    slots: Slab<Slot>,
    /// The boxes of the memos removed, each with its inputs' list, for the
    /// next ones.
    spare: Box<Pool<Vec<MemoKey>>>,
    /// Each source id's memo, or `None` (a cell or a local).
    by_src: Vec<Option<MemoKey>>,
    /// The log pool: one buffer for each recompute running at once.
    pool: RefCell<Vec<Vec<u32>>>,
    /// Recomputes' read lists waiting for the call to return.
    commits: RefCell<Vec<Commit>>,
    tails: RefCell<Vec<u32>>,
    /// Memos that changed, whose readers the next flush upgrades.
    upgrades: RefCell<Vec<MemoKey>>,
    /// Recomputes since the last flush.
    runs: Cell<u64>,
    /// Propagation's: memos flagged and not yet walked.
    pub(crate) flagged: Vec<MemoKey>,
    /// Propagation's: check dirt on lanes already run, validated at the
    /// boundary.
    pub(crate) checks: Vec<(NodeId, u8)>,
    /// The flush's: the upgrade list, taken while it walks.
    walking: Vec<MemoKey>,
    /// Recompute every memo on every hit and compare (a test aid).
    recheck: bool,
    /// A Paint recheck runs ([`super::Phases::recheck_paint`]): see
    /// [`Self::frozen_read`].
    frozen: Cell<bool>,
    /// Reads, while frozen, of memos that were not clean.
    unclean: Cell<u32>,
    /// Flagged memos whose value a frozen read took back, to set aside
    /// again when the recheck ends.
    thawed: RefCell<Vec<MemoKey>>,
    #[cfg(feature = "mutants")]
    mutant: Option<MemoMutant>,
}

impl Memos {
    pub(crate) fn new(recheck: bool) -> Self {
        Self {
            slots: Slab::new(),
            spare: Box::default(),
            by_src: Vec::new(),
            pool: RefCell::new(Vec::new()),
            commits: RefCell::new(Vec::new()),
            tails: RefCell::new(Vec::new()),
            upgrades: RefCell::new(Vec::new()),
            runs: Cell::new(0),
            flagged: Vec::new(),
            checks: Vec::new(),
            walking: Vec::new(),
            recheck,
            frozen: Cell::new(false),
            unclean: Cell::new(0),
            thawed: RefCell::new(Vec::new()),
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    /// Freeze the memos for a Paint recheck: reads validate nothing
    /// ([`Self::frozen_read`]) until [`Self::thaw`].
    pub(crate) fn freeze(&self) {
        self.frozen.set(true);
    }

    /// Reads, while frozen, of memos that were not clean: each is a reader
    /// a mark missed.
    pub(crate) fn unclean_reads(&self) -> u32 {
        self.unclean.get()
    }

    /// Whether a read of `key` takes its value without validating it:
    /// only while frozen. A clean memo's value is read as it is. A flagged
    /// one is counted as not clean and its value set aside is read (and
    /// set aside again by [`Self::thaw`]), so its flag, inputs and value
    /// are as before. A memo never computed is counted and computed: no
    /// value exists to read, and only a reader whose last run did not read
    /// it reads it here. That computation is not undone: its run and its
    /// read edges land in the next frame. As the read is counted, its
    /// reader is reported, so a recheck that reports nothing changed
    /// nothing.
    #[inline]
    pub(crate) fn frozen_read(&self, key: MemoKey) -> bool {
        if !self.frozen.get() {
            return false;
        }
        let Some(slot) = self.slots.get(key) else {
            return false;
        };
        let flag = slot.flag.get();
        if flag & (LEVEL | CHANGED) != CLEAN {
            self.unclean.set(self.unclean.get() + 1);
        }
        match flag & LEVEL {
            CLEAN => true,
            NEW => false,
            _ => {
                slot.cache.restore();
                self.thawed.borrow_mut().push(key);
                true
            }
        }
    }

    /// End a Paint recheck: each flagged memo a read took the value of has
    /// it set aside again, and reads validate again.
    pub(crate) fn thaw(&mut self) {
        self.frozen.set(false);
        self.unclean.set(0);
        for key in self.thawed.get_mut().drain(..) {
            if let Some(slot) = self.slots.get_mut(key) {
                slot.cache.stash();
            }
        }
    }

    #[cfg(feature = "mutants")]
    pub(crate) const fn plant(&mut self, mutant: MemoMutant) {
        self.mutant = Some(mutant);
    }

    pub(crate) const fn set_recheck(&mut self, on: bool) {
        self.recheck = on;
    }

    #[cfg(feature = "mutants")]
    fn backdates_always(&self) -> bool {
        self.mutant == Some(MemoMutant::BackdateAlways)
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unused_self)]
    const fn backdates_always(&self) -> bool {
        false
    }

    /// [`MemoMutant::SkipCheck`] is planted.
    #[cfg(feature = "mutants")]
    pub(crate) fn skips_checks(&self) -> bool {
        self.mutant == Some(MemoMutant::SkipCheck)
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unused_self)]
    pub(crate) const fn skips_checks(&self) -> bool {
        false
    }

    /// A new memo with source id `src`, never computed; its state is bound
    /// once inserted ([`Self::bind`]).
    pub(crate) fn insert<S: Send + 'static, T: PartialEq + Send + 'static>(
        &mut self,
        src: u32,
        f: fn(&Rd<'_, lane::Memo>, StateId<S>) -> T,
    ) -> Memo<T> {
        let (room, inputs) = self.spare.take().unzip();
        let cache = Cache {
            f,
            value: OnceCell::new(),
            old: Cell::new(None),
        };
        let key = self.slots.insert(Slot {
            src,
            flag: Cell::new(NEW),
            inputs: inputs.unwrap_or_default(),
            state: None,
            cache: pool::boxed(room, cache),
        });
        let at = src as usize;
        if self.by_src.len() <= at {
            self.by_src.resize(at + 1, None);
        }
        self.by_src[at] = Some(key);
        Memo {
            key,
            src,
            value: PhantomData,
        }
    }

    /// One past the largest memo slot index given so far.
    pub(crate) const fn slots_end(&self) -> u32 {
        self.slots.slots()
    }

    /// Memo `key` computes from state `state`.
    pub(crate) fn bind(&mut self, key: MemoKey, state: StateKey) {
        if let Some(slot) = self.slots.get_mut(key) {
            slot.state = Some(state);
        }
    }

    /// Free memo `key`'s slot (its state was removed).
    pub(crate) fn remove(&mut self, key: MemoKey) {
        let Some(Slot {
            src,
            mut inputs,
            cache,
            ..
        }) = self.slots.remove(key)
        else {
            return;
        };
        if let Some(at) = self.by_src.get_mut(src as usize) {
            *at = None;
        }
        inputs.clear();
        self.spare.put(cache, inputs);
    }

    /// Memo `key` read a memo since removed, and its read list was closed
    /// up over it (`Edges::free_source`): drop the removed memos from its
    /// inputs. Its next recompute may log the closed-up list again, which
    /// commits nothing and so leaves its inputs as they are; a removed key
    /// left there would make every Check of it recompute instead of
    /// validating its other inputs (F-370).
    pub(crate) fn drop_dead_inputs(&mut self, key: MemoKey) {
        let Some(slot) = self.slots.get_mut(key) else {
            return;
        };
        let mut inputs = std::mem::take(&mut slot.inputs);
        inputs.retain(|&input| self.slots.contains(input));
        if let Some(slot) = self.slots.get_mut(key) {
            slot.inputs = inputs;
        }
    }

    /// Source `src`'s memo, if it is one.
    pub(crate) fn of(&self, src: u32) -> Option<MemoKey> {
        self.by_src.get(src as usize).copied().flatten()
    }

    /// Memo `key`'s source id.
    pub(crate) fn src(&self, key: MemoKey) -> Option<u32> {
        self.slots.get(key).map(|slot| slot.src)
    }

    /// Memo `key`'s value, once validated.
    pub(crate) fn value<T: 'static>(&self, key: MemoKey) -> Option<&T> {
        self.slots
            .get(key)?
            .cache
            .value()
            .downcast_ref::<OnceCell<T>>()?
            .get()
    }

    /// Flag memo `key` at `level` (Check or Stale), under `&mut`: a clean
    /// one sets its value aside and joins [`Self::flagged`], so its readers
    /// are flagged next; a Check one may become Stale; any other stays.
    pub(crate) fn flag(&mut self, key: MemoKey, level: u8) {
        let Some(slot) = self.slots.get_mut(key) else {
            return;
        };
        let flag = slot.flag.get_mut();
        debug_assert!(*flag & (RUNNING | CHANGED) == 0, "flagged mid-validation");
        match *flag & LEVEL {
            CLEAN => {
                *flag = level;
                slot.cache.stash();
                self.flagged.push(key);
            }
            CHECK if level == STALE => *flag = STALE,
            _ => {}
        }
    }

    /// The upgrade walk's: a memo reader of a memo that changed must
    /// recompute, if it is flagged; a clean one computed from the new
    /// value already.
    pub(crate) fn upgrade(&mut self, key: MemoKey) {
        if let Some(slot) = self.slots.get_mut(key) {
            let flag = slot.flag.get_mut();
            if *flag & LEVEL == CHECK {
                *flag = (*flag & !LEVEL) | STALE;
            }
        }
    }

    /// Validate memo `key` (see the module doc): afterwards it holds its
    /// value. Returns whether the value changed since its readers last
    /// ran (its upgrade walk waits).
    ///
    /// # Panics
    ///
    /// When `key` was removed, or the memo reads itself through its inputs
    /// (a cycle).
    pub(crate) fn validate(&self, env: Env<'_>, key: MemoKey) -> bool {
        let slot = self
            .slots
            .get(key)
            .unwrap_or_else(|| panic!("a memo was read after its state was removed"));
        let flag = slot.flag.get();
        assert!(
            flag & RUNNING == 0,
            "memo {} reads itself through its inputs: a memo cycle",
            slot.src
        );
        match flag & LEVEL {
            CLEAN => self.recheck(env, slot),
            CHECK => {
                slot.flag.set(flag | RUNNING);
                let stale = slot
                    .inputs
                    .iter()
                    .any(|&input| !self.slots.contains(input) || self.validate(env, input));
                slot.flag.set(flag);
                if stale {
                    self.recompute(env, key, slot);
                } else {
                    slot.cache.restore();
                    slot.flag.set(CLEAN);
                    self.recheck(env, slot);
                }
            }
            _ => self.recompute(env, key, slot),
        }
        slot.flag.get() & CHANGED != 0
    }

    /// Recompute `slot` (memo `key`), logging its reads for the flush.
    fn recompute(&self, env: Env<'_>, key: MemoKey, slot: &Slot) {
        let state = slot
            .state
            .expect("a memo computes only once its state is inserted");
        slot.flag.set(slot.flag.get() | RUNNING);
        let buffer = self.pool.borrow_mut().pop().unwrap_or_default();
        let log = Log::for_memo(buffer);
        let outcome = slot
            .cache
            .compute(env, state, &log, self.backdates_always());
        self.runs.set(self.runs.get() + 1);
        let mut tail = log.into_tail();
        {
            let mut tails = self.tails.borrow_mut();
            let start = u32::try_from(tails.len()).expect("fewer than 2^32 memo reads");
            tails.extend_from_slice(&tail);
            self.commits.borrow_mut().push(Commit {
                key,
                start,
                len: tail.len() as u32,
            });
        }
        tail.clear();
        self.pool.borrow_mut().push(tail);
        if outcome == Outcome::Changed {
            slot.flag.set(CLEAN | CHANGED);
            self.upgrades.borrow_mut().push(key);
        } else {
            slot.flag.set(CLEAN);
            if outcome == Outcome::Equal {
                // A result kept as equal is checked on the spot.
                self.recheck(env, slot);
            }
        }
    }

    /// With [`super::Config::recheck_memos`]: a fresh compute of a clean
    /// memo must equal its value (its reads are logged nowhere).
    fn recheck(&self, env: Env<'_>, slot: &Slot) {
        if !self.recheck {
            return;
        }
        let Some(state) = slot.state else {
            return;
        };
        let flag = slot.flag.get();
        slot.flag.set(flag | RUNNING);
        let buffer = self.pool.borrow_mut().pop().unwrap_or_default();
        let log = Log::for_memo(buffer);
        let equal = slot.cache.recheck(env, state, &log);
        let mut tail = log.into_tail();
        tail.clear();
        self.pool.borrow_mut().push(tail);
        slot.flag.set(flag);
        assert!(
            equal,
            "memo {}'s value differs from a fresh compute: an input changed unmarked, or a \
             recompute was dropped as equal (Config::recheck_memos)",
            slot.src
        );
    }

    /// The flush's first half: commit the read lists the recomputes logged,
    /// each memo's inputs with its list, and count the runs.
    pub(crate) fn commit(&mut self, edges: &mut Edges, table: &NodeTable, visits: &mut Visits) {
        visits.memo_runs_add(self.runs.take());
        let commits = self.commits.get_mut();
        if commits.is_empty() {
            return;
        }
        let tails = self.tails.get_mut();
        for commit in commits.drain(..) {
            let start = commit.start as usize;
            let tail = &tails[start..start + commit.len as usize];
            let Some(slot) = self.slots.get_mut(commit.key) else {
                continue;
            };
            if edges.commit_memo(table, commit.key, slot.src, tail, visits) {
                let by_src = &self.by_src;
                slot.inputs.clear();
                slot.inputs.extend(
                    tail.iter()
                        .filter_map(|&src| by_src.get(src as usize).copied().flatten()),
                );
            }
        }
        tails.clear();
    }

    /// Whether a memo recomputed since the last flush: only a recompute
    /// queues a read list or a change, so a reader call that ran none
    /// skips both flushes.
    #[inline]
    pub(crate) fn computed(&self) -> bool {
        let computed = self.runs.get() != 0;
        debug_assert!(
            computed || (self.commits.borrow().is_empty() && self.upgrades.borrow().is_empty()),
            "a memo's read list or change was queued without a recompute"
        );
        computed
    }

    /// Whether a memo changed and its upgrade walk waits.
    pub(crate) fn has_upgrades(&mut self) -> bool {
        !self.upgrades.get_mut().is_empty()
    }

    /// Take the memos that changed for the upgrade walk; give the list
    /// back with [`Self::walked`].
    pub(crate) fn take_upgrades(&mut self) -> Vec<MemoKey> {
        let list = std::mem::take(&mut self.walking);
        std::mem::replace(self.upgrades.get_mut(), list)
    }

    /// The upgrade walk is done: each memo's change is no longer news, and
    /// the list's buffer is kept.
    pub(crate) fn walked(&mut self, mut list: Vec<MemoKey>) {
        for &key in &list {
            if let Some(slot) = self.slots.get_mut(key) {
                *slot.flag.get_mut() &= !CHANGED;
            }
        }
        list.clear();
        self.walking = list;
    }
}

impl fmt::Debug for Memos {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Memos")
            .field("memos", &self.slots.len())
            .finish_non_exhaustive()
    }
}
