use std::any::Any;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;

use kui::composites::AxisRange;
use parking_lot::{Mutex, MutexGuard};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::{SelectionChange, SelectionChangeKind};

use super::{TableDataError, TableKey};

// This is a pending-detail coalescing threshold, not a logical table limit.
const MAX_PENDING_SOURCE_CHANGES: usize = 32;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DataRevisions {
    pub content: u64,
    pub ordering: u64,
    pub universe: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ColumnRevisions {
    pub content: u64,
    pub order: u64,
    pub schema: u64,
    pub metrics: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ChangedColumns<ColumnKey> {
    All,
    Keys(SmallVec<[ColumnKey; 4]>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DataChangeKind<ColumnKey> {
    Cells {
        rows: SmallVec<[AxisRange; 4]>,
        columns: ChangedColumns<ColumnKey>,
    },
    Rows(SmallVec<[AxisRange; 4]>),
    Dimensions,
    Ordering,
    Universe,
    Reset,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DataChangeSet<ColumnKey> {
    pub sequence: u64,
    pub revisions: DataRevisions,
    pub kind: DataChangeKind<ColumnKey>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ColumnChangeKind {
    Descriptors(SmallVec<[AxisRange; 4]>),
    Metrics(SmallVec<[AxisRange; 4]>),
    Dimensions,
    Order,
    Schema,
    Reset,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ColumnMetricDamage<ColumnKey> {
    Keys(SmallVec<[ColumnKey; 4]>),
    All,
}

impl<ColumnKey: Eq> ColumnMetricDamage<ColumnKey> {
    #[must_use]
    pub fn affects(&self, key: &ColumnKey) -> bool {
        match self {
            Self::Keys(keys) => keys.contains(key),
            Self::All => true,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ColumnChangeSet<ColumnKey> {
    pub sequence: u64,
    pub revisions: ColumnRevisions,
    pub kind: ColumnChangeKind,
    /// Stable-key metric evidence carried independently from structural kind.
    ///
    /// Pending delivery may coalesce `Metrics` with `Order`, `Schema`, or
    /// `Reset`; this bounded field must survive that merge so an accepted
    /// resize can be acknowledged without interpreting a stale display index.
    pub metric_damage: Option<ColumnMetricDamage<ColumnKey>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TableChangeSet<ColumnKey> {
    Data(DataChangeSet<ColumnKey>),
    Columns(ColumnChangeSet<ColumnKey>),
}

/// Consumes a committed source change and retains only the newest state needed
/// for a conservative reset after bounded publication overflow.
pub(crate) trait CoalescingReset {
    fn into_reset(self) -> Self;
}

impl<ColumnKey: TableKey> CoalescingReset for TableChangeSet<ColumnKey> {
    fn into_reset(self) -> Self {
        match self {
            Self::Data(mut change) => {
                change.kind = DataChangeKind::Reset;
                Self::Data(change)
            }
            Self::Columns(mut change) => {
                change.kind = ColumnChangeKind::Reset;
                change.metric_damage = Some(ColumnMetricDamage::All);
                Self::Columns(change)
            }
        }
    }
}

impl<RowKey: TableKey> CoalescingReset for SelectionChange<RowKey> {
    fn into_reset(self) -> Self {
        Self {
            sequence: self.sequence,
            snapshot: self.snapshot,
            kind: SelectionChangeKind::Reset,
        }
    }
}

#[cfg(test)]
impl CoalescingReset for u64 {
    fn into_reset(self) -> Self {
        self
    }
}

/// RAII ownership of one source callback registration.
pub struct TableSubscription {
    cancel: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl TableSubscription {
    /// Creates a subscription whose cancellation runs exactly once on drop.
    pub fn new(cancel: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self {
            cancel: Some(Box::new(cancel)),
        }
    }

    /// Creates a subscription with no cancellation work.
    pub const fn empty() -> Self {
        Self { cancel: None }
    }
}

impl Drop for TableSubscription {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

pub type TableChangeListener<Change> = Arc<dyn Fn(Change) + Send + Sync>;
type ChangeListener<Change> = TableChangeListener<Change>;

/// One immutable source snapshot paired with its live change subscription.
///
/// The source captures both sides under one registration handshake, so a
/// racing publication is represented by either `snapshot` or a delivered
/// change. A publication may be represented by both; consumers must retain
/// normal sequence/revision filtering.
#[must_use = "dropping a TableSourceBinding drops its live source subscription"]
pub struct TableSourceBinding<Snapshot: ?Sized> {
    pub snapshot: Arc<Snapshot>,
    pub subscription: TableSubscription,
}

impl<Snapshot: ?Sized> TableSourceBinding<Snapshot> {
    pub fn new(snapshot: Arc<Snapshot>, subscription: TableSubscription) -> Self {
        Self {
            snapshot,
            subscription,
        }
    }

    pub fn into_parts(self) -> (Arc<Snapshot>, TableSubscription) {
        (self.snapshot, self.subscription)
    }
}

struct BroadcasterState<Change> {
    next_id: u64,
    listeners: FxHashMap<u64, ChangeListener<Change>>,
    publishing: bool,
    queued: VecDeque<QueuedChange<Change>>,
    queued_is_reset: bool,
}

struct QueuedChange<Change> {
    change: Change,
    listeners: SmallVec<[ChangeListener<Change>; 4]>,
    reset: bool,
}

type RetiredChanges<Change> = SmallVec<[QueuedChange<Change>; 1]>;

struct BroadcastDrainGuard<Change> {
    state: Arc<Mutex<BroadcasterState<Change>>>,
    armed: bool,
}

type PanicPayload = Box<dyn Any + Send + 'static>;

fn preserve_first_panic(first: &mut Option<PanicPayload>, panic: PanicPayload) {
    if first.is_none() {
        *first = Some(panic);
        return;
    }

    if let Err(drop_panic) = catch_unwind(AssertUnwindSafe(|| drop(panic))) {
        // A later panic payload may itself panic while being dropped. Its
        // replacement payload cannot be resumed without losing the first
        // failure, so leak only that exceptional payload instead of risking a
        // double-panic abort.
        std::mem::forget(drop_panic);
    }
}

fn drop_catching_panic<Value>(value: Value, first: &mut Option<PanicPayload>) {
    if let Err(panic) = catch_unwind(AssertUnwindSafe(|| drop(value))) {
        preserve_first_panic(first, panic);
    }
}

fn dispose_queued_change<Change>(queued: QueuedChange<Change>, first: &mut Option<PanicPayload>) {
    let QueuedChange {
        change,
        listeners,
        reset: _,
    } = queued;
    for listener in listeners {
        drop_catching_panic(listener, first);
    }
    drop_catching_panic(change, first);
}

fn dispose_retired_changes<Change>(
    retired: impl IntoIterator<Item = QueuedChange<Change>>,
    first: &mut Option<PanicPayload>,
) {
    for queued in retired {
        dispose_queued_change(queued, first);
    }
}

impl<Change> Drop for BroadcastDrainGuard<Change> {
    fn drop(&mut self) {
        if self.armed {
            self.state.lock().publishing = false;
        }
    }
}

/// Reusable source-local callback hub. Publication snapshots listeners before
/// invoking them so callbacks may unsubscribe or re-enter safely.
pub(crate) struct ChangeBroadcaster<Change> {
    state: Arc<Mutex<BroadcasterState<Change>>>,
}

impl<Change> Clone for ChangeBroadcaster<Change> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

impl<Change> Default for ChangeBroadcaster<Change> {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(BroadcasterState {
                next_id: 1,
                listeners: FxHashMap::default(),
                publishing: false,
                queued: VecDeque::new(),
                queued_is_reset: false,
            })),
        }
    }
}

impl<Change> ChangeBroadcaster<Change>
where
    Change: CoalescingReset + Clone + Send + Sync + 'static,
{
    /// Atomically capture one immutable source snapshot and install its
    /// listener under the broadcaster serialization lock.
    ///
    /// The snapshot closure must be a pure immutable load. It runs before
    /// listener insertion so unwinding cannot leak a registration. Mutable
    /// sources must propagate token exhaustion as the typed error returned
    /// here; an empty subscription is not a valid fallback.
    pub(crate) fn subscribe_and_snapshot<Snapshot: ?Sized>(
        &self,
        listener: TableChangeListener<Change>,
        snapshot: impl FnOnce() -> Arc<Snapshot>,
    ) -> Result<TableSourceBinding<Snapshot>, TableDataError> {
        let state = Arc::clone(&self.state);
        let (snapshot, id) = {
            let mut state = state.lock();
            let snapshot = snapshot();
            let id = state.next_id;
            let next_id = id.checked_add(1).ok_or_else(|| {
                TableDataError::invalid("table change listener sequence exhausted")
            })?;
            state.next_id = next_id;
            state.listeners.insert(id, listener);
            (snapshot, id)
        };
        let weak = Arc::downgrade(&state);
        let subscription = TableSubscription::new(move || {
            if let Some(state) = weak.upgrade() {
                let removed = {
                    let mut state = state.lock();
                    state.listeners.remove(&id)
                };
                drop(removed);
            }
        });
        Ok(TableSourceBinding::new(snapshot, subscription))
    }

    /// Publish one already-committed change and consume its source mutation
    /// guard as one unskippable operation.
    ///
    /// Enqueueing and listener snapshotting happen while `source_guard` still
    /// serializes the committed source snapshot. The guard is then dropped
    /// before retired user-owned values, listener callbacks, or drain recovery
    /// can run. The return value reports whether this call owned the drain.
    pub(crate) fn publish_after_unlock<SourceState: ?Sized>(
        &self,
        change: Change,
        source_guard: MutexGuard<'_, SourceState>,
    ) -> bool {
        self.publish_after_unlock_with(change, source_guard, || {})
    }

    /// Publish after infallibly enqueueing one committed change and running
    /// source-internal completion bookkeeping before releasing its mutation
    /// transaction.
    ///
    /// The broadcaster lock remains held through `before_unlock` and source
    /// guard release. An already-active drain therefore cannot dequeue this
    /// change until the committed source transaction is unlocked. A
    /// bookkeeping panic is preserved while unlock, retired-value cleanup,
    /// and delivery finish, then resumed on the publishing thread.
    pub(super) fn publish_after_unlock_with<SourceState: ?Sized>(
        &self,
        change: Change,
        source_guard: MutexGuard<'_, SourceState>,
        before_unlock: impl FnOnce(),
    ) -> bool {
        let mut first_panic = None;
        let retired = {
            let mut state = self.state.lock();
            let retired = Self::enqueue_change_locked(&mut state, change);
            if let Err(panic) = catch_unwind(AssertUnwindSafe(before_unlock)) {
                preserve_first_panic(&mut first_panic, panic);
            }
            drop(source_guard);
            retired
        };
        self.finish_publication(retired, first_panic)
    }

    /// Publish a change whose source state is already actor-serialized.
    ///
    /// Lock-based sources must use [`Self::publish_after_unlock`] so they
    /// cannot accidentally dispatch callbacks while retaining their mutation
    /// guard.
    pub(crate) fn publish_unlocked(&self, change: Change) -> bool {
        let retired = {
            let mut state = self.state.lock();
            Self::enqueue_change_locked(&mut state, change)
        };
        self.finish_publication(retired, None)
    }

    fn enqueue_change_locked(
        state: &mut BroadcasterState<Change>,
        change: Change,
    ) -> RetiredChanges<Change> {
        let listeners = state.listeners.values().cloned().collect::<SmallVec<_>>();
        let mut queued = QueuedChange {
            change,
            listeners,
            reset: false,
        };
        let mut retired = RetiredChanges::new();
        if state.queued_is_reset {
            queued.reset = true;
            debug_assert!(state.queued.len() <= 1);
            retired.reserve(state.queued.len());
            while let Some(change) = state.queued.pop_front() {
                retired.push(change);
            }
            state.queued.push_back(queued);
        } else if state.queued.len() >= MAX_PENDING_SOURCE_CHANGES {
            queued.reset = true;
            retired.reserve(state.queued.len());
            while let Some(change) = state.queued.pop_front() {
                retired.push(change);
            }
            state.queued.push_back(queued);
            state.queued_is_reset = true;
        } else {
            state.queued.push_back(queued);
        }
        retired
    }

    fn finish_publication(
        &self,
        retired: RetiredChanges<Change>,
        mut first_panic: Option<PanicPayload>,
    ) -> bool {
        let owns_drain = {
            let mut state = self.state.lock();
            if state.publishing {
                false
            } else {
                state.publishing = true;
                true
            }
        };
        dispose_retired_changes(retired, &mut first_panic);
        if owns_drain {
            Self::drain_state(&self.state, &mut first_panic);
        }
        if let Some(panic) = first_panic {
            resume_unwind(panic);
        }
        owns_drain
    }

    /// Drain a FIFO whose dispatch ownership was claimed by one publication
    /// entry point.
    /// Listener callbacks run without either broadcaster or source mutation
    /// locks. Nested publications remain FIFO below the pending threshold. An
    /// overflow replaces pending details with one reset for the newest change
    /// and the listeners captured by that newest publication.
    fn drain_state(
        state: &Arc<Mutex<BroadcasterState<Change>>>,
        first_panic: &mut Option<PanicPayload>,
    ) {
        let mut drain = BroadcastDrainGuard {
            state: Arc::clone(state),
            armed: true,
        };
        loop {
            let next = {
                let mut state = state.lock();
                let Some(change) = state.queued.pop_front() else {
                    state.queued_is_reset = false;
                    state.publishing = false;
                    drain.armed = false;
                    break;
                };
                if state.queued_is_reset {
                    debug_assert!(state.queued.is_empty());
                }
                change
            };
            let QueuedChange {
                change,
                listeners,
                reset,
            } = next;
            let change = if reset {
                match catch_unwind(AssertUnwindSafe(|| change.into_reset())) {
                    Ok(change) => change,
                    Err(panic) => {
                        preserve_first_panic(first_panic, panic);
                        for listener in listeners {
                            drop_catching_panic(listener, first_panic);
                        }
                        continue;
                    }
                }
            } else {
                change
            };
            for listener in listeners {
                if let Err(panic) = catch_unwind(AssertUnwindSafe(|| {
                    listener(change.clone());
                })) {
                    preserve_first_panic(first_panic, panic);
                }
                drop_catching_panic(listener, first_panic);
            }
            drop_catching_panic(change, first_panic);
        }
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn set_next_listener_id_for_test(&self, next_id: u64) {
        self.state.lock().next_id = next_id;
    }
}

pub(crate) fn validate_stable_keys<Key: TableKey>(keys: impl IntoIterator<Item = Key>) -> bool {
    let mut seen = rustc_hash::FxHashSet::default();
    keys.into_iter().all(|key| seen.insert(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SelectionChange, SelectionChangeKind, TableErrorKind, TableSelection};
    use kui::alloc_counter::{AllocSnapshot, SystemCountingAllocator};
    use std::fmt;
    use std::hash::{Hash, Hasher};
    use std::sync::{Barrier, Condvar, Mutex as StdMutex, mpsc};
    use std::time::Duration;

    const EXPECTED_PENDING_CAPACITY: usize = MAX_PENDING_SOURCE_CHANGES;
    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    #[global_allocator]
    static TEST_ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

    struct TestGate {
        released: StdMutex<bool>,
        wake: Condvar,
    }

    impl TestGate {
        fn new() -> Self {
            Self {
                released: StdMutex::new(false),
                wake: Condvar::new(),
            }
        }

        fn wait(&self) {
            let released = self.released.lock().unwrap();
            drop(
                self.wake
                    .wait_while(released, |released| !*released)
                    .unwrap(),
            );
        }

        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.wake.notify_all();
        }
    }

    struct BlockedDataListener {
        first_gate: Arc<TestGate>,
        reset_gate: Arc<TestGate>,
        first_entered: mpsc::Receiver<()>,
        reset_entered: mpsc::Receiver<()>,
        received: Arc<StdMutex<Vec<TableChangeSet<u64>>>>,
        _binding: TableSourceBinding<()>,
    }

    struct ReentrantDropKey {
        id: u64,
        state: std::sync::Weak<Mutex<BroadcasterState<TableChangeSet<ReentrantDropKey>>>>,
        dropped: mpsc::Sender<()>,
    }

    struct SourceMutationDropKey {
        id: u64,
        source_mutation: Arc<Mutex<()>>,
        dropped: mpsc::Sender<()>,
    }

    struct ClonePanicChange {
        sequence: u64,
        remaining_panics: Arc<std::sync::atomic::AtomicUsize>,
    }

    struct RetiredDropChange {
        sequence: u64,
        panic_on_drop: bool,
        dropped: Arc<StdMutex<Vec<u64>>>,
    }

    impl Clone for ClonePanicChange {
        fn clone(&self) -> Self {
            if self
                .remaining_panics
                .fetch_update(
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                    |remaining| remaining.checked_sub(1),
                )
                .is_ok()
            {
                panic!("intentional change clone panic");
            }
            Self {
                sequence: self.sequence,
                remaining_panics: Arc::clone(&self.remaining_panics),
            }
        }
    }

    impl CoalescingReset for ClonePanicChange {
        fn into_reset(self) -> Self {
            self
        }
    }

    impl Clone for RetiredDropChange {
        fn clone(&self) -> Self {
            Self {
                sequence: self.sequence,
                panic_on_drop: self.panic_on_drop,
                dropped: Arc::clone(&self.dropped),
            }
        }
    }

    impl CoalescingReset for RetiredDropChange {
        fn into_reset(self) -> Self {
            self
        }
    }

    impl Drop for RetiredDropChange {
        fn drop(&mut self) {
            self.dropped.lock().unwrap().push(self.sequence);
            if self.panic_on_drop {
                std::panic::panic_any(self.sequence);
            }
        }
    }

    struct PanicOnDrop {
        drops: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            self.drops.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            panic!("intentional panic payload drop panic");
        }
    }

    impl fmt::Debug for ReentrantDropKey {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter
                .debug_struct("ReentrantDropKey")
                .field("id", &self.id)
                .finish_non_exhaustive()
        }
    }

    impl Clone for ReentrantDropKey {
        fn clone(&self) -> Self {
            Self {
                id: self.id,
                state: self.state.clone(),
                dropped: self.dropped.clone(),
            }
        }
    }

    impl PartialEq for ReentrantDropKey {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }

    impl Eq for ReentrantDropKey {}

    impl Hash for ReentrantDropKey {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.id.hash(state);
        }
    }

    impl Drop for ReentrantDropKey {
        fn drop(&mut self) {
            if let Some(state) = self.state.upgrade() {
                drop(state.lock());
            }
            let _ = self.dropped.send(());
        }
    }

    impl fmt::Debug for SourceMutationDropKey {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter
                .debug_struct("SourceMutationDropKey")
                .field("id", &self.id)
                .finish_non_exhaustive()
        }
    }

    impl Clone for SourceMutationDropKey {
        fn clone(&self) -> Self {
            Self {
                id: self.id,
                source_mutation: Arc::clone(&self.source_mutation),
                dropped: self.dropped.clone(),
            }
        }
    }

    impl PartialEq for SourceMutationDropKey {
        fn eq(&self, other: &Self) -> bool {
            self.id == other.id
        }
    }

    impl Eq for SourceMutationDropKey {}

    impl Hash for SourceMutationDropKey {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.id.hash(state);
        }
    }

    impl Drop for SourceMutationDropKey {
        fn drop(&mut self) {
            drop(self.source_mutation.lock());
            let _ = self.dropped.send(());
        }
    }

    fn subscribe_blocked_data_listener(
        changes: &ChangeBroadcaster<TableChangeSet<u64>>,
        first_reset_sequence: u64,
    ) -> BlockedDataListener {
        let received = Arc::new(StdMutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        let first_gate = Arc::new(TestGate::new());
        let callback_first_gate = Arc::clone(&first_gate);
        let reset_gate = Arc::new(TestGate::new());
        let callback_reset_gate = Arc::clone(&reset_gate);
        let (first_entered_tx, first_entered) = mpsc::channel();
        let (reset_entered_tx, reset_entered) = mpsc::channel();
        let binding = changes
            .subscribe_and_snapshot(
                Arc::new(move |change| {
                    let change_sequence = sequence(&change);
                    sink.lock().unwrap().push(change);
                    if change_sequence == 1 {
                        first_entered_tx.send(()).unwrap();
                        callback_first_gate.wait();
                    } else if change_sequence == first_reset_sequence {
                        reset_entered_tx.send(()).unwrap();
                        callback_reset_gate.wait();
                    }
                }),
                || Arc::new(()),
            )
            .unwrap();
        BlockedDataListener {
            first_gate,
            reset_gate,
            first_entered,
            reset_entered,
            received,
            _binding: binding,
        }
    }

    fn publish_data_concurrently(
        changes: &ChangeBroadcaster<TableChangeSet<u64>>,
        sequences: impl IntoIterator<Item = u64>,
    ) -> Vec<bool> {
        let sequences = sequences.into_iter().collect::<Vec<_>>();
        let start = Arc::new(Barrier::new(sequences.len() + 1));
        let publishers = sequences
            .into_iter()
            .map(|sequence| {
                let changes = changes.clone();
                let start = Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    changes.publish_unlocked(data_change(sequence))
                })
            })
            .collect::<Vec<_>>();
        start.wait();
        publishers
            .into_iter()
            .map(|publisher| publisher.join().unwrap())
            .collect()
    }

    fn pending_change(
        changes: &ChangeBroadcaster<TableChangeSet<u64>>,
    ) -> (usize, TableChangeSet<u64>) {
        let (len, change, reset) = {
            let state = changes.state.lock();
            let pending = state
                .queued
                .front()
                .expect("blocked drain retains one pending change");
            (state.queued.len(), pending.change.clone(), pending.reset)
        };
        let change = if reset { change.into_reset() } else { change };
        (len, change)
    }

    fn assert_data_reset(change: &TableChangeSet<u64>, expected_sequence: u64) {
        let TableChangeSet::Data(change) = change else {
            panic!("data source overflow must retain a data reset");
        };
        assert_eq!(change.sequence, expected_sequence);
        assert_eq!(change.revisions.content, expected_sequence);
        assert_eq!(change.revisions.ordering, expected_sequence);
        assert_eq!(change.revisions.universe, expected_sequence);
        assert!(matches!(change.kind, DataChangeKind::Reset));
    }

    fn data_change(sequence: u64) -> TableChangeSet<u64> {
        TableChangeSet::Data(DataChangeSet {
            sequence,
            revisions: DataRevisions {
                content: sequence,
                ordering: sequence,
                universe: sequence,
            },
            kind: DataChangeKind::Rows(smallvec::smallvec![
                AxisRange::from_u64(sequence, sequence + 1).unwrap()
            ]),
        })
    }

    fn column_change(sequence: u64) -> TableChangeSet<u64> {
        TableChangeSet::Columns(ColumnChangeSet {
            sequence,
            revisions: ColumnRevisions {
                content: sequence,
                order: sequence,
                schema: sequence,
                metrics: sequence,
            },
            kind: ColumnChangeKind::Metrics(smallvec::smallvec![
                AxisRange::from_u64(sequence, sequence + 1).unwrap()
            ]),
            metric_damage: Some(ColumnMetricDamage::Keys(smallvec::smallvec![sequence])),
        })
    }

    fn selection_change(sequence: u64) -> SelectionChange<u64> {
        let mut snapshot = TableSelection::default();
        snapshot.rows.select_key(sequence);
        SelectionChange {
            sequence,
            snapshot: Arc::new(snapshot),
            kind: SelectionChangeKind::Rows {
                changed_keys: Arc::from([sequence]),
                changed_ranges: Arc::from([]),
                all_except_changed: false,
            },
        }
    }

    fn sequence(change: &TableChangeSet<u64>) -> u64 {
        match change {
            TableChangeSet::Data(change) => change.sequence,
            TableChangeSet::Columns(change) => change.sequence,
        }
    }

    #[test]
    fn subscribe_and_snapshot_covers_a_store_racing_enqueue() {
        use arc_swap::ArcSwap;
        use std::sync::{Arc, Mutex, mpsc};

        let snapshot = Arc::new(ArcSwap::from_pointee(0_u64));
        let changes = ChangeBroadcaster::<u64>::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let (captured_tx, captured_rx) = mpsc::channel();
        let (stored_tx, stored_rx) = mpsc::channel();

        let writer = {
            let snapshot = Arc::clone(&snapshot);
            let changes = changes.clone();
            std::thread::spawn(move || {
                captured_rx.recv().unwrap();
                snapshot.store(Arc::new(1));
                stored_tx.send(()).unwrap();
                changes.publish_unlocked(1);
            })
        };

        let binding = changes
            .subscribe_and_snapshot(
                Arc::new(move |change| sink.lock().unwrap().push(change)),
                || {
                    let captured = snapshot.load_full();
                    captured_tx.send(()).unwrap();
                    stored_rx.recv().unwrap();
                    captured
                },
            )
            .unwrap();

        writer.join().unwrap();
        assert_eq!(*binding.snapshot, 0);
        assert_eq!(seen.lock().unwrap().as_slice(), &[1]);
    }

    #[test]
    fn listener_token_exhaustion_is_a_typed_error() {
        let changes = ChangeBroadcaster::<u64>::default();
        changes.set_next_listener_id_for_test(u64::MAX);
        let result = changes.subscribe_and_snapshot(Arc::new(|_| {}), || Arc::new(0));
        let error = match result {
            Ok(_) => panic!("exhausted listener ids may not produce a binding"),
            Err(error) => error,
        };
        assert_eq!(error.kind, TableErrorKind::InvalidSource);
    }

    #[test]
    fn committed_bookkeeping_unwind_still_delivers_unlocks_and_leaves_broadcaster_reusable() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let changes = ChangeBroadcaster::<TableChangeSet<u64>>::default();
        let source_mutation = Arc::new(Mutex::new(()));
        let delivered = Arc::new(StdMutex::new(Vec::new()));
        let sink = Arc::clone(&delivered);
        let binding = changes
            .subscribe_and_snapshot(
                Arc::new(move |change| sink.lock().unwrap().push(sequence(&change))),
                || Arc::new(()),
            )
            .unwrap();

        let mutation_guard = source_mutation.lock();
        let panic = catch_unwind(AssertUnwindSafe(|| {
            changes.publish_after_unlock_with(data_change(1), mutation_guard, || {
                panic!("intentional committed bookkeeping panic");
            });
        }));
        assert!(panic.is_err());
        assert_eq!(delivered.lock().unwrap().as_slice(), &[1]);
        assert!(source_mutation.try_lock().is_some());

        changes.publish_unlocked(data_change(2));
        assert_eq!(delivered.lock().unwrap().as_slice(), &[1, 2]);
        let state = changes.state.lock();
        assert!(!state.publishing);
        assert!(state.queued.is_empty());
        drop(state);
        drop(binding);
    }

    #[test]
    fn active_drainer_cannot_reach_a_queued_callback_before_source_unlock() {
        let changes = ChangeBroadcaster::<TableChangeSet<u64>>::default();
        let source_mutation = Arc::new(Mutex::new(()));
        let first_gate = Arc::new(TestGate::new());
        let callback_first_gate = Arc::clone(&first_gate);
        let callback_source_mutation = Arc::clone(&source_mutation);
        let (first_entered_tx, first_entered_rx) = mpsc::channel();
        let (second_called_tx, second_called_rx) = mpsc::channel();
        let binding = changes
            .subscribe_and_snapshot(
                Arc::new(move |change| match sequence(&change) {
                    1 => {
                        first_entered_tx.send(()).unwrap();
                        callback_first_gate.wait();
                    }
                    2 => {
                        second_called_tx
                            .send(callback_source_mutation.try_lock().is_some())
                            .unwrap();
                    }
                    _ => {}
                }),
                || Arc::new(()),
            )
            .unwrap();

        let drain_changes = changes.clone();
        let drainer = std::thread::spawn(move || drain_changes.publish_unlocked(data_change(1)));
        first_entered_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("the active drain must enter its first callback");

        let before_unlock_gate = Arc::new(TestGate::new());
        let publisher_gate = Arc::clone(&before_unlock_gate);
        let (before_unlock_tx, before_unlock_rx) = mpsc::channel();
        let publish_changes = changes.clone();
        let publish_source_mutation = Arc::clone(&source_mutation);
        let publisher = std::thread::spawn(move || {
            let mutation_guard = publish_source_mutation.lock();
            publish_changes.publish_after_unlock_with(data_change(2), mutation_guard, move || {
                before_unlock_tx.send(()).unwrap();
                publisher_gate.wait();
            })
        });
        before_unlock_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("publisher must reach its pre-unlock bookkeeping hook");
        assert!(
            changes.state.is_locked(),
            "the broadcaster lock must close the enqueue-to-source-unlock race"
        );

        first_gate.release();
        assert!(
            second_called_rx
                .recv_timeout(Duration::from_millis(50))
                .is_err(),
            "the active drain reached the queued callback before source unlock"
        );
        before_unlock_gate.release();
        assert!(
            second_called_rx
                .recv_timeout(TEST_TIMEOUT)
                .expect("the queued callback must run after source unlock"),
            "the queued callback observed the source mutation lock still held"
        );
        assert!(drainer.join().unwrap());
        publisher.join().unwrap();
        drop(binding);
    }

    #[test]
    fn repeated_callback_unwind_after_overflow_keeps_publication_storage_bounded() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let changes = ChangeBroadcaster::<TableChangeSet<u64>>::default();
        let callback_changes = changes.clone();
        let binding = changes
            .subscribe_and_snapshot(
                Arc::new(move |change| {
                    let base = sequence(&change);
                    if base % 1_000 == 1 {
                        for offset in 2..=EXPECTED_PENDING_CAPACITY as u64 + 8 {
                            callback_changes.publish_unlocked(data_change(base + offset));
                        }
                    }
                    panic!("intentional publication callback unwind");
                }),
                || Arc::new(()),
            )
            .unwrap();

        let mut warmed_capacity = None;
        for cycle in 0..64 {
            let sequence = cycle * 1_000 + 1;
            assert!(
                catch_unwind(AssertUnwindSafe(|| {
                    changes.publish_unlocked(data_change(sequence));
                }))
                .is_err()
            );
            let state = changes.state.lock();
            assert!(!state.publishing);
            assert!(!state.queued_is_reset);
            assert!(state.queued.is_empty());
            let capacity = *warmed_capacity.get_or_insert(state.queued.capacity());
            assert_eq!(state.queued.capacity(), capacity);
        }
        drop(binding);
    }

    #[test]
    fn sustained_reset_replacement_reuses_the_warmed_queue_allocation() {
        let changes = ChangeBroadcaster::<TableChangeSet<u64>>::default();
        let final_sequence = 50_000;
        let listener = subscribe_blocked_data_listener(&changes, final_sequence);
        let drain_changes = changes.clone();
        let drainer = std::thread::spawn(move || {
            drain_changes.publish_unlocked(data_change(1));
        });
        listener
            .first_entered
            .recv_timeout(TEST_TIMEOUT)
            .expect("first listener invocation must block the active drain");

        for sequence in 2..=EXPECTED_PENDING_CAPACITY as u64 + 2 {
            changes.publish_unlocked(data_change(sequence));
        }
        assert!(changes.state.lock().queued_is_reset);

        let before = AllocSnapshot::current_thread();
        for sequence in 10_000..11_000 {
            changes.publish_unlocked(data_change(sequence));
        }
        let allocations = AllocSnapshot::current_thread().delta_since(before);
        assert_eq!(allocations.allocs, 0);
        assert_eq!(allocations.deallocs, 0);

        changes.publish_unlocked(data_change(final_sequence));
        listener.first_gate.release();
        listener
            .reset_entered
            .recv_timeout(TEST_TIMEOUT)
            .expect("the final reset must reach the blocked listener");
        listener.reset_gate.release();
        drainer.join().unwrap();
    }

    #[test]
    fn blocked_listener_bounds_concurrent_publishers_to_one_newest_data_reset() {
        let changes = ChangeBroadcaster::<TableChangeSet<u64>>::default();
        let first_reset_sequence = 20_000;
        let listener = subscribe_blocked_data_listener(&changes, first_reset_sequence);
        let (drained_tx, drained_rx) = mpsc::channel();
        let drain_changes = changes.clone();
        let drainer = std::thread::spawn(move || {
            let owns_drain = drain_changes.publish_unlocked(data_change(1));
            drained_tx.send(()).unwrap();
            owns_drain
        });
        listener
            .first_entered
            .recv_timeout(TEST_TIMEOUT)
            .expect("first listener invocation must enter without holding broadcaster state");

        let initial_publish_owners = publish_data_concurrently(
            &changes,
            (0..EXPECTED_PENDING_CAPACITY).map(|offset| offset as u64 + 2),
        );
        let at_capacity = changes.state.lock().queued.len();
        let overflow_owned_drain = changes.publish_unlocked(data_change(10_000));
        let after_overflow = changes.state.lock().queued.len();
        let more_publish_owners =
            publish_data_concurrently(&changes, (0..8).map(|offset| 11_000 + offset));
        let newest_owned_drain = changes.publish_unlocked(data_change(first_reset_sequence));
        let (latest_pending_len, latest_pending_change) = pending_change(&changes);

        listener.first_gate.release();
        listener
            .reset_entered
            .recv_timeout(TEST_TIMEOUT)
            .expect("the coalesced reset must reach its listener without deadlock");
        let post_reset_publish_owners =
            publish_data_concurrently(&changes, (0..8).map(|offset| 30_000 + offset));
        let final_sequence = 40_000;
        let final_owned_drain = changes.publish_unlocked(data_change(final_sequence));
        let (during_reset_pending_len, during_reset_latest_change) = pending_change(&changes);
        listener.reset_gate.release();
        drained_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("bounded pending delivery must drain without deadlock");
        assert!(drainer.join().unwrap());

        assert_eq!(at_capacity, EXPECTED_PENDING_CAPACITY);
        assert_eq!(after_overflow, 1);
        assert_eq!(latest_pending_len, 1);
        assert!(initial_publish_owners.iter().all(|owns| !owns));
        assert!(!overflow_owned_drain);
        assert!(more_publish_owners.iter().all(|owns| !owns));
        assert!(!newest_owned_drain);
        assert!(post_reset_publish_owners.iter().all(|owns| !owns));
        assert!(!final_owned_drain);
        assert_data_reset(&latest_pending_change, first_reset_sequence);
        assert_eq!(during_reset_pending_len, 1);
        assert_data_reset(&during_reset_latest_change, final_sequence);
        let received = listener.received.lock().unwrap();
        assert_eq!(received.len(), 3);
        assert_eq!(sequence(&received[0]), 1);
        assert_data_reset(&received[1], first_reset_sequence);
        assert_data_reset(&received[2], final_sequence);
    }

    #[test]
    fn overflow_drops_discarded_listener_snapshots_outside_the_broadcaster_lock() {
        use std::sync::{Condvar, Mutex as StdMutex, Weak, mpsc};
        use std::time::Duration;

        struct LockOnDrop {
            state: Weak<Mutex<BroadcasterState<TableChangeSet<u64>>>>,
            dropped: mpsc::Sender<()>,
        }

        impl Drop for LockOnDrop {
            fn drop(&mut self) {
                if let Some(state) = self.state.upgrade() {
                    drop(state.lock());
                }
                let _ = self.dropped.send(());
            }
        }

        let changes = ChangeBroadcaster::<TableChangeSet<u64>>::default();
        let gate = Arc::new((StdMutex::new(false), Condvar::new()));
        let callback_gate = Arc::clone(&gate);
        let (entered_tx, entered_rx) = mpsc::channel();
        let blocker = changes
            .subscribe_and_snapshot(
                Arc::new(move |_| {
                    entered_tx.send(()).unwrap();
                    let (released, wake) = &*callback_gate;
                    let released = released.lock().unwrap();
                    drop(wake.wait_while(released, |released| !*released).unwrap());
                }),
                || Arc::new(()),
            )
            .unwrap();

        let (drained_tx, drained_rx) = mpsc::channel();
        let drain_changes = changes.clone();
        let drainer = std::thread::spawn(move || {
            assert!(drain_changes.publish_unlocked(data_change(1)));
            drained_tx.send(()).unwrap();
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("blocking listener must enter");

        let (dropped_tx, dropped_rx) = mpsc::channel();
        let drop_probe = LockOnDrop {
            state: Arc::downgrade(&changes.state),
            dropped: dropped_tx,
        };
        let discarded = changes
            .subscribe_and_snapshot(
                Arc::new(move |_| {
                    let _ = &drop_probe;
                }),
                || Arc::new(()),
            )
            .unwrap();
        assert!(!changes.publish_unlocked(data_change(2)));
        drop(discarded);
        for sequence in 3..=EXPECTED_PENDING_CAPACITY as u64 + 1 {
            assert!(!changes.publish_unlocked(data_change(sequence)));
        }
        assert_eq!(changes.state.lock().queued.len(), EXPECTED_PENDING_CAPACITY);

        let (overflow_tx, overflow_rx) = mpsc::channel();
        let overflow_changes = changes.clone();
        let publisher = std::thread::spawn(move || {
            let owns_drain = overflow_changes.publish_unlocked(data_change(10_000));
            overflow_tx.send(owns_drain).unwrap();
        });
        let overflow_owned_drain = match overflow_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(owns_drain) => owns_drain,
            Err(error) => {
                let (released, wake) = &*gate;
                *released.lock().unwrap() = true;
                wake.notify_all();
                panic!("discarding overflow entries while locked deadlocked: {error}");
            }
        };
        dropped_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("discarded listener closure must be released outside the broadcaster lock");
        {
            let (released, wake) = &*gate;
            *released.lock().unwrap() = true;
            wake.notify_all();
        }
        drained_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("drainer must finish after the blocking listener is released");

        assert!(!overflow_owned_drain);
        publisher.join().unwrap();
        drainer.join().unwrap();
        drop(blocker);
    }

    #[test]
    fn overflow_retires_key_detail_after_the_source_mutation_transaction() {
        let changes = ChangeBroadcaster::<TableChangeSet<SourceMutationDropKey>>::default();
        let source_mutation = Arc::new(Mutex::new(()));
        let (dropped_tx, dropped_rx) = mpsc::channel();
        changes.state.lock().publishing = true;
        assert!(
            !changes.publish_unlocked(TableChangeSet::Data(DataChangeSet {
                sequence: 1,
                revisions: DataRevisions::default(),
                kind: DataChangeKind::Dimensions,
            }))
        );

        changes.publish_unlocked(TableChangeSet::Data(DataChangeSet {
            sequence: 2,
            revisions: DataRevisions::default(),
            kind: DataChangeKind::Cells {
                rows: SmallVec::new(),
                columns: ChangedColumns::Keys(smallvec::smallvec![SourceMutationDropKey {
                    id: 7,
                    source_mutation: Arc::clone(&source_mutation),
                    dropped: dropped_tx,
                }]),
            },
        }));
        for sequence in 3..=EXPECTED_PENDING_CAPACITY as u64 {
            changes.publish_unlocked(TableChangeSet::Data(DataChangeSet {
                sequence,
                revisions: DataRevisions::default(),
                kind: DataChangeKind::Dimensions,
            }));
        }
        assert_eq!(changes.state.lock().queued.len(), EXPECTED_PENDING_CAPACITY);

        let overflow_changes = changes.clone();
        let overflow_mutation = Arc::clone(&source_mutation);
        let publisher = std::thread::spawn(move || {
            let mutation_guard = overflow_mutation.lock();
            overflow_changes.publish_after_unlock(
                TableChangeSet::Data(DataChangeSet {
                    sequence: 10_000,
                    revisions: DataRevisions::default(),
                    kind: DataChangeKind::Dimensions,
                }),
                mutation_guard,
            );
        });

        dropped_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("retired key must re-enter source mutation after the transaction is released");
        publisher.join().unwrap();
        changes.state.lock().publishing = false;
        assert!(
            changes.publish_unlocked(TableChangeSet::Data(DataChangeSet {
                sequence: 10_001,
                revisions: DataRevisions::default(),
                kind: DataChangeKind::Dimensions,
            }))
        );
    }

    #[test]
    fn retired_cleanup_finishes_every_entry_before_resuming_the_first_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let changes = ChangeBroadcaster::<RetiredDropChange>::default();
        let dropped = Arc::new(StdMutex::new(Vec::new()));
        let change = |sequence| RetiredDropChange {
            sequence,
            panic_on_drop: sequence == 1 || sequence == 17,
            dropped: Arc::clone(&dropped),
        };
        changes.state.lock().publishing = true;
        assert!(!changes.publish_unlocked(change(1)));
        for sequence in 2..=EXPECTED_PENDING_CAPACITY as u64 {
            assert!(!changes.publish_unlocked(change(sequence)));
        }

        let panic = catch_unwind(AssertUnwindSafe(|| {
            changes.publish_unlocked(change(10_000));
        }))
        .expect_err("retired cleanup must resume its first destructor panic");
        assert_eq!(*panic.downcast::<u64>().unwrap(), 1);
        assert_eq!(
            dropped.lock().unwrap().as_slice(),
            &(1..=EXPECTED_PENDING_CAPACITY as u64).collect::<Vec<_>>()
        );

        changes.state.lock().publishing = false;
        assert!(changes.publish_unlocked(change(10_001)));
        assert_eq!(dropped.lock().unwrap().last(), Some(&10_001));
        let state = changes.state.lock();
        assert!(!state.publishing);
        assert!(state.queued.is_empty());
    }

    #[test]
    fn cancellation_drops_the_final_listener_closure_outside_the_broadcaster_lock() {
        struct ListenerDropProbe {
            state: std::sync::Weak<Mutex<BroadcasterState<TableChangeSet<u64>>>>,
            dropped: mpsc::Sender<()>,
        }

        impl Drop for ListenerDropProbe {
            fn drop(&mut self) {
                if let Some(state) = self.state.upgrade() {
                    drop(state.lock());
                }
                let _ = self.dropped.send(());
            }
        }

        let changes = ChangeBroadcaster::<TableChangeSet<u64>>::default();
        let (dropped_tx, dropped_rx) = mpsc::channel();
        let probe = ListenerDropProbe {
            state: Arc::downgrade(&changes.state),
            dropped: dropped_tx,
        };
        let binding = changes
            .subscribe_and_snapshot(
                Arc::new(move |_| {
                    let _ = &probe;
                }),
                || Arc::new(()),
            )
            .unwrap();
        let (cancelled_tx, cancelled_rx) = mpsc::channel();
        let canceller = std::thread::spawn(move || {
            drop(binding);
            cancelled_tx.send(()).unwrap();
        });

        cancelled_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("listener cancellation must not drop its callback under the state lock");
        dropped_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("cancellation must release the final listener closure");
        canceller.join().unwrap();
        assert!(changes.state.lock().listeners.is_empty());
    }

    #[test]
    fn overflow_converts_key_bearing_change_to_reset_outside_the_broadcaster_lock() {
        let changes = ChangeBroadcaster::<TableChangeSet<ReentrantDropKey>>::default();
        let gate = Arc::new(TestGate::new());
        let callback_gate = Arc::clone(&gate);
        let (entered_tx, entered_rx) = mpsc::channel();
        let blocker = changes
            .subscribe_and_snapshot(
                Arc::new(move |_| {
                    entered_tx.send(()).unwrap();
                    callback_gate.wait();
                }),
                || Arc::new(()),
            )
            .unwrap();

        let (drained_tx, drained_rx) = mpsc::channel();
        let drain_changes = changes.clone();
        let drainer = std::thread::spawn(move || {
            assert!(
                drain_changes.publish_unlocked(TableChangeSet::Data(DataChangeSet {
                    sequence: 1,
                    revisions: DataRevisions::default(),
                    kind: DataChangeKind::Dimensions,
                }))
            );
            drained_tx.send(()).unwrap();
        });
        entered_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("blocking listener must enter");
        for sequence in 2..=EXPECTED_PENDING_CAPACITY as u64 + 1 {
            assert!(
                !changes.publish_unlocked(TableChangeSet::Data(DataChangeSet {
                    sequence,
                    revisions: DataRevisions::default(),
                    kind: DataChangeKind::Dimensions,
                }))
            );
        }

        let (dropped_tx, dropped_rx) = mpsc::channel();
        let key = ReentrantDropKey {
            id: 7,
            state: Arc::downgrade(&changes.state),
            dropped: dropped_tx,
        };
        let (overflow_tx, overflow_rx) = mpsc::channel();
        let overflow_changes = changes.clone();
        let publisher = std::thread::spawn(move || {
            let owns_drain =
                overflow_changes.publish_unlocked(TableChangeSet::Data(DataChangeSet {
                    sequence: 10_000,
                    revisions: DataRevisions {
                        content: 10_000,
                        ordering: 10_000,
                        universe: 10_000,
                    },
                    kind: DataChangeKind::Cells {
                        rows: SmallVec::new(),
                        columns: ChangedColumns::Keys(smallvec::smallvec![key]),
                    },
                }));
            overflow_tx.send(owns_drain).unwrap();
        });
        let overflow_owned_drain = match overflow_rx.recv_timeout(TEST_TIMEOUT) {
            Ok(owns_drain) => owns_drain,
            Err(error) => {
                gate.release();
                std::mem::forget(blocker);
                std::mem::forget(changes);
                panic!("reset conversion dropped a key while locked: {error}");
            }
        };
        gate.release();
        dropped_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("reset conversion must release key-bearing detail outside the state lock");
        drained_rx
            .recv_timeout(TEST_TIMEOUT)
            .expect("key-bearing reset must drain without deadlock");

        assert!(!overflow_owned_drain);
        publisher.join().unwrap();
        drainer.join().unwrap();
        drop(blocker);
    }

    #[test]
    fn callback_panics_finish_reentrant_pending_delivery_before_resuming_the_first_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};

        let changes = ChangeBroadcaster::<TableChangeSet<u64>>::default();
        let delivered_sequences = Arc::new(StdMutex::new(Vec::new()));
        let delivery_sink = Arc::clone(&delivered_sequences);
        let recording_binding = changes
            .subscribe_and_snapshot(
                Arc::new(move |change| delivery_sink.lock().unwrap().push(sequence(&change))),
                || Arc::new(()),
            )
            .unwrap();
        let reentered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let payload_drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let panickers = (0..2)
            .map(|_| {
                let callback_changes = changes.clone();
                let callback_reentered = Arc::clone(&reentered);
                let callback_payload_drops = Arc::clone(&payload_drops);
                changes
                    .subscribe_and_snapshot(
                        Arc::new(move |change| {
                            if sequence(&change) == 1 {
                                if !callback_reentered
                                    .swap(true, std::sync::atomic::Ordering::AcqRel)
                                {
                                    assert!(!callback_changes.publish_unlocked(data_change(2)));
                                }
                                panic_any(PanicOnDrop {
                                    drops: Arc::clone(&callback_payload_drops),
                                });
                            }
                        }),
                        || Arc::new(()),
                    )
                    .unwrap()
            })
            .collect::<Vec<_>>();

        let panic = catch_unwind(AssertUnwindSafe(|| {
            changes.publish_unlocked(data_change(1));
        }))
        .expect_err("drain must resume its first callback panic after recovery");
        std::mem::forget(panic);

        {
            let state = changes.state.lock();
            assert!(!state.publishing);
            assert!(state.queued.is_empty());
        }
        assert_eq!(delivered_sequences.lock().unwrap().as_slice(), &[1, 2]);
        assert_eq!(
            payload_drops.load(std::sync::atomic::Ordering::Acquire),
            1,
            "the later panic payload must be dropped under its own unwind boundary"
        );
        changes.publish_unlocked(data_change(3));
        assert_eq!(delivered_sequences.lock().unwrap().as_slice(), &[1, 2, 3]);
        drop(panickers);
        drop(recording_binding);
    }

    #[test]
    fn clone_panic_continues_other_listeners_and_pending_changes_before_resuming() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let changes = ChangeBroadcaster::<ClonePanicChange>::default();
        let first_seen = Arc::new(StdMutex::new(Vec::new()));
        let second_seen = Arc::new(StdMutex::new(Vec::new()));
        let subscribe = |seen: Arc<StdMutex<Vec<u64>>>| {
            changes
                .subscribe_and_snapshot(
                    Arc::new(move |change| seen.lock().unwrap().push(change.sequence)),
                    || Arc::new(()),
                )
                .unwrap()
        };
        let first = subscribe(Arc::clone(&first_seen));
        let second = subscribe(Arc::clone(&second_seen));
        let remaining_panics = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let change = |sequence| ClonePanicChange {
            sequence,
            remaining_panics: Arc::clone(&remaining_panics),
        };

        changes.state.lock().publishing = true;
        assert!(!changes.publish_unlocked(change(1)));
        assert!(!changes.publish_unlocked(change(2)));
        changes.state.lock().publishing = false;
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                changes.publish_unlocked(change(3));
            }))
            .is_err()
        );

        {
            let state = changes.state.lock();
            assert!(!state.publishing);
            assert!(state.queued.is_empty());
        }
        let first_before_reuse = first_seen.lock().unwrap().clone();
        let second_before_reuse = second_seen.lock().unwrap().clone();
        assert_eq!(
            first_before_reuse
                .iter()
                .filter(|sequence| **sequence == 1)
                .count()
                + second_before_reuse
                    .iter()
                    .filter(|sequence| **sequence == 1)
                    .count(),
            1
        );
        assert!(first_before_reuse.contains(&2));
        assert!(second_before_reuse.contains(&2));
        assert!(first_before_reuse.contains(&3));
        assert!(second_before_reuse.contains(&3));
        changes.publish_unlocked(change(4));
        assert!(first_seen.lock().unwrap().contains(&4));
        assert!(second_seen.lock().unwrap().contains(&4));
        drop(first);
        drop(second);
    }

    #[test]
    fn reentrant_column_overflow_delivers_one_newest_reset_with_full_metric_damage() {
        let changes = ChangeBroadcaster::<TableChangeSet<u64>>::default();
        let callback_changes = changes.clone();
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        let pending_high_water = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let callback_high_water = Arc::clone(&pending_high_water);
        let newest_sequence = EXPECTED_PENDING_CAPACITY as u64 + 9;
        let binding = changes
            .subscribe_and_snapshot(
                Arc::new(move |change| {
                    let change_sequence = sequence(&change);
                    sink.lock().unwrap().push(change);
                    if change_sequence == 1 {
                        for nested_sequence in 2..=newest_sequence {
                            assert!(
                                !callback_changes.publish_unlocked(column_change(nested_sequence))
                            );
                        }
                        callback_high_water.store(
                            callback_changes.state.lock().queued.len(),
                            std::sync::atomic::Ordering::Release,
                        );
                    }
                }),
                || Arc::new(()),
            )
            .unwrap();

        changes.publish_unlocked(column_change(1));
        drop(binding);

        assert_eq!(
            pending_high_water.load(std::sync::atomic::Ordering::Acquire),
            1
        );
        let received = received.lock().unwrap();
        assert_eq!(received.len(), 2);
        assert!(matches!(
            &received[1],
            TableChangeSet::Columns(ColumnChangeSet {
                sequence,
                revisions: ColumnRevisions {
                    content,
                    order,
                    schema,
                    metrics,
                },
                kind: ColumnChangeKind::Reset,
                metric_damage: Some(ColumnMetricDamage::All),
            }) if *sequence == newest_sequence
                && *content == newest_sequence
                && *order == newest_sequence
                && *schema == newest_sequence
                && *metrics == newest_sequence
        ));
    }

    #[test]
    fn reentrant_selection_overflow_keeps_the_latest_snapshot_in_one_reset() {
        let changes = ChangeBroadcaster::<SelectionChange<u64>>::default();
        let callback_changes = changes.clone();
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&received);
        let pending_high_water = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let callback_high_water = Arc::clone(&pending_high_water);
        let newest_sequence = EXPECTED_PENDING_CAPACITY as u64 + 9;
        let binding = changes
            .subscribe_and_snapshot(
                Arc::new(move |change| {
                    let change_sequence = change.sequence;
                    sink.lock().unwrap().push(change);
                    if change_sequence == 1 {
                        for nested_sequence in 2..=newest_sequence {
                            assert!(
                                !callback_changes
                                    .publish_unlocked(selection_change(nested_sequence))
                            );
                        }
                        callback_high_water.store(
                            callback_changes.state.lock().queued.len(),
                            std::sync::atomic::Ordering::Release,
                        );
                    }
                }),
                || Arc::new(TableSelection::<u64>::default()),
            )
            .unwrap();

        changes.publish_unlocked(selection_change(1));
        drop(binding);

        assert_eq!(
            pending_high_water.load(std::sync::atomic::Ordering::Acquire),
            1
        );
        let received = received.lock().unwrap();
        assert_eq!(received.len(), 2);
        assert_eq!(received[1].sequence, newest_sequence);
        assert!(matches!(received[1].kind, SelectionChangeKind::Reset));
        assert!(
            received[1]
                .snapshot
                .rows
                .contains_explicit(&newest_sequence)
        );
    }
}
