use std::sync::Arc;

use arc_swap::ArcSwap;
use kui::composites::{CellRange, TableIndex};
use smallvec::SmallVec;
use tokio::sync::Notify;

use super::{TableDataError, TableErrorKind, TableKey};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DemandPriority {
    Visible,
    Overscan,
    Predicted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DemandDirection {
    Negative,
    Stationary,
    Positive,
}

/// A bounded union of logical demand rectangles at one priority tier.
///
/// Regions are always non-empty, ordered, disjoint, and normalized. Adjacent
/// rectangles are coalesced whenever their union is itself one rectangle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableDemandWindow {
    regions: SmallVec<[CellRange; 3]>,
    priority: DemandPriority,
}

impl TableDemandWindow {
    pub fn new(
        priority: DemandPriority,
        regions: SmallVec<[CellRange; 3]>,
    ) -> Result<Self, TableDataError> {
        if regions.len() > 3 {
            return Err(TableDataError::invalid(
                "a table demand window may contain at most three rectangles",
            ));
        }
        let mut regions = regions;
        for region in &regions {
            if region.rows.is_empty() || region.columns.is_empty() {
                return Err(TableDataError::invalid(
                    "table demand rectangles must be non-empty",
                ));
            }
        }
        for pair in regions.windows(2) {
            if !region_is_ordered_before(pair[0], pair[1]) {
                return Err(TableDataError::invalid(
                    "table demand rectangles must already be in canonical order",
                ));
            }
        }
        for left in 0..regions.len() {
            for right in left + 1..regions.len() {
                if !regions_overlap(regions[left], regions[right]) {
                    continue;
                }
                return Err(TableDataError::invalid(
                    "table demand rectangles must be disjoint",
                ));
            }
        }
        let mut index = 0;
        while index + 1 < regions.len() {
            if let Some(coalesced) = coalesce_adjacent(regions[index], regions[index + 1]) {
                regions[index] = coalesced;
                regions.remove(index + 1);
            } else {
                index += 1;
            }
        }
        Ok(Self { regions, priority })
    }

    #[must_use]
    pub fn regions(&self) -> &[CellRange] {
        &self.regions
    }

    #[must_use]
    pub const fn priority(&self) -> DemandPriority {
        self.priority
    }
}

fn region_is_ordered_before(first: CellRange, second: CellRange) -> bool {
    (
        first.rows.start(),
        first.columns.start(),
        first.rows.end_exclusive(),
        first.columns.end_exclusive(),
    ) < (
        second.rows.start(),
        second.columns.start(),
        second.rows.end_exclusive(),
        second.columns.end_exclusive(),
    )
}

fn ranges_overlap(first: kui::composites::AxisRange, second: kui::composites::AxisRange) -> bool {
    first.start() < second.end_exclusive() && second.start() < first.end_exclusive()
}

fn regions_overlap(first: CellRange, second: CellRange) -> bool {
    ranges_overlap(first.rows, second.rows) && ranges_overlap(first.columns, second.columns)
}

fn coalesce_adjacent(first: CellRange, second: CellRange) -> Option<CellRange> {
    let columns_are_adjacent = first.columns.end_exclusive() == second.columns.start();
    if first.rows == second.rows && columns_are_adjacent {
        return Some(CellRange::new(
            first.rows,
            kui::composites::AxisRange::new(first.columns.start(), second.columns.end_exclusive())
                .expect("two non-empty adjacent column ranges have an ordered union"),
        ));
    }
    let rows_are_adjacent = first.rows.end_exclusive() == second.rows.start();
    if first.columns == second.columns && rows_are_adjacent {
        return Some(CellRange::new(
            kui::composites::AxisRange::new(first.rows.start(), second.rows.end_exclusive())
                .expect("two non-empty adjacent row ranges have an ordered union"),
            first.columns,
        ));
    }
    None
}

#[derive(Clone, Debug)]
pub struct TableViewportDemand<ColumnKey> {
    epoch: u64,
    policy: Arc<TableDemandPolicy<ColumnKey>>,
}

#[derive(Clone, Debug)]
struct TableDemandPolicy<ColumnKey> {
    data_generation: u64,
    visible: TableDemandWindow,
    overscan: TableDemandWindow,
    predicted: TableDemandWindow,
    column_keys: Arc<[(TableIndex, ColumnKey)]>,
    row_direction: DemandDirection,
    column_direction: DemandDirection,
    row_velocity: f64,
    column_velocity: f64,
}

impl<ColumnKey: TableKey> TableViewportDemand<ColumnKey> {
    pub fn new(
        epoch: u64,
        data_generation: u64,
        visible: TableDemandWindow,
        overscan: TableDemandWindow,
        predicted: TableDemandWindow,
        column_keys: Arc<[(TableIndex, ColumnKey)]>,
    ) -> Result<Self, TableDataError> {
        let demand = Self {
            epoch,
            policy: Arc::new(TableDemandPolicy {
                data_generation,
                visible,
                overscan,
                predicted,
                column_keys,
                row_direction: DemandDirection::Stationary,
                column_direction: DemandDirection::Stationary,
                row_velocity: 0.0,
                column_velocity: 0.0,
            }),
        };
        demand.validate()?;
        Ok(demand)
    }

    pub fn with_motion(
        mut self,
        row_direction: DemandDirection,
        row_velocity: f64,
        column_direction: DemandDirection,
        column_velocity: f64,
    ) -> Result<Self, TableDataError> {
        let policy = Arc::make_mut(&mut self.policy);
        policy.row_direction = row_direction;
        policy.row_velocity = row_velocity;
        policy.column_direction = column_direction;
        policy.column_velocity = column_velocity;
        self.validate_motion()?;
        Ok(self)
    }

    /// Re-epoch one immutable demand policy without rebuilding or comparing a
    /// wide stable-column projection.
    pub fn with_epoch(&self, epoch: u64) -> Result<Self, TableDataError> {
        if epoch == 0 {
            return Err(TableDataError::invalid(
                "table demand epoch must be nonzero",
            ));
        }
        Ok(Self {
            epoch,
            policy: Arc::clone(&self.policy),
        })
    }

    pub(crate) fn same_policy_identity(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.policy, &other.policy)
    }

    #[must_use]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    #[must_use]
    pub fn data_generation(&self) -> u64 {
        self.policy.data_generation
    }

    #[must_use]
    pub fn visible(&self) -> &TableDemandWindow {
        &self.policy.visible
    }

    #[must_use]
    pub fn overscan(&self) -> &TableDemandWindow {
        &self.policy.overscan
    }

    #[must_use]
    pub fn predicted(&self) -> &TableDemandWindow {
        &self.policy.predicted
    }

    #[must_use]
    pub fn column_keys(&self) -> &[(TableIndex, ColumnKey)] {
        &self.policy.column_keys
    }

    #[must_use]
    pub fn row_direction(&self) -> DemandDirection {
        self.policy.row_direction
    }

    #[must_use]
    pub fn column_direction(&self) -> DemandDirection {
        self.policy.column_direction
    }

    #[must_use]
    pub fn row_velocity(&self) -> f64 {
        self.policy.row_velocity
    }

    #[must_use]
    pub fn column_velocity(&self) -> f64 {
        self.policy.column_velocity
    }

    fn validate(&self) -> Result<(), TableDataError> {
        if self.epoch == 0 {
            return Err(TableDataError::invalid(
                "table demand epoch must be nonzero",
            ));
        }
        if self.visible().priority() != DemandPriority::Visible
            || self.overscan().priority() != DemandPriority::Overscan
            || self.predicted().priority() != DemandPriority::Predicted
        {
            return Err(TableDataError::invalid(
                "table demand windows have mismatched priority tiers",
            ));
        }
        self.validate_motion()?;
        if !window_contains(self.overscan().regions(), self.visible().regions()) {
            return Err(TableDataError::invalid(
                "the overscan demand union must contain the visible union",
            ));
        }
        if !window_contains(self.predicted().regions(), self.overscan().regions()) {
            return Err(TableDataError::invalid(
                "the predicted demand union must contain the overscan union",
            ));
        }
        let mut previous = None;
        let mut stable_keys = rustc_hash::FxHashSet::default();
        for (index, key) in self.column_keys().iter() {
            if previous.is_some_and(|prior| prior >= *index) {
                return Err(TableDataError::invalid(
                    "demand column keys must be strictly ordered by display index",
                ));
            }
            if !self
                .predicted()
                .regions()
                .iter()
                .any(|region| region.columns.contains(*index))
            {
                return Err(TableDataError::invalid(
                    "demand column keys must lie inside the predicted union",
                ));
            }
            if !stable_keys.insert(key) {
                return Err(TableDataError::invalid(
                    "demand column keys must be unique within the predicted projection",
                ));
            }
            previous = Some(*index);
        }
        Ok(())
    }

    fn validate_motion(&self) -> Result<(), TableDataError> {
        if !self.row_velocity().is_finite() || !self.column_velocity().is_finite() {
            return Err(TableDataError::invalid(
                "table demand velocities must be finite",
            ));
        }
        for (direction, velocity) in [
            (self.row_direction(), self.row_velocity()),
            (self.column_direction(), self.column_velocity()),
        ] {
            let matches_direction = match direction {
                DemandDirection::Negative => velocity < 0.0,
                DemandDirection::Stationary => velocity == 0.0,
                DemandDirection::Positive => velocity > 0.0,
            };
            if !matches_direction {
                return Err(TableDataError::invalid(
                    "demand velocity sign must match its declared direction",
                ));
            }
        }
        Ok(())
    }
}

fn window_contains(outer: &[CellRange], inner: &[CellRange]) -> bool {
    inner
        .iter()
        .all(|inner| union_contains_region(outer, *inner))
}

fn union_contains_region(outer: &[CellRange], inner: CellRange) -> bool {
    let mut row_cuts =
        SmallVec::<[TableIndex; 6]>::from_slice(&[inner.rows.start(), inner.rows.end_exclusive()]);
    for region in outer {
        let start = region.rows.start().max(inner.rows.start());
        let end = region.rows.end_exclusive().min(inner.rows.end_exclusive());
        if start < end {
            row_cuts.push(start);
            row_cuts.push(end);
        }
    }
    row_cuts.sort_unstable();
    row_cuts.dedup();

    for rows in row_cuts.windows(2) {
        let row_start = rows[0];
        let row_end = rows[1];
        if row_start == row_end {
            continue;
        }
        let mut columns = SmallVec::<[(TableIndex, TableIndex); 2]>::new();
        for region in outer {
            if region.rows.start() <= row_start && row_end <= region.rows.end_exclusive() {
                let start = region.columns.start().max(inner.columns.start());
                let end = region
                    .columns
                    .end_exclusive()
                    .min(inner.columns.end_exclusive());
                if start < end {
                    columns.push((start, end));
                }
            }
        }
        columns.sort_unstable();
        let mut covered_until = inner.columns.start();
        for (start, end) in columns {
            if start > covered_until {
                return false;
            }
            covered_until = covered_until.max(end);
            if covered_until == inner.columns.end_exclusive() {
                break;
            }
        }
        if covered_until < inner.columns.end_exclusive() {
            return false;
        }
    }
    true
}

enum DemandState<ColumnKey> {
    Open(Option<Arc<TableViewportDemand<ColumnKey>>>),
    Released,
}

/// Source-selected authorization for demand retained by a latest-value slot.
///
/// Generic sources must choose explicitly: `Discard` accepts without retaining
/// demand, `Unbounded` delegates input-memory policy to that source, and
/// `ProjectionEntries` rejects an over-budget stable-column projection before
/// the slot retains it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TableDemandRetentionPolicy {
    /// Accept without retaining a latest value or notifying a receiver.
    Discard,
    Unbounded,
    ProjectionEntries {
        maximum: usize,
    },
}

impl TableDemandRetentionPolicy {
    fn authorize<ColumnKey: TableKey>(
        self,
        demand: &TableViewportDemand<ColumnKey>,
    ) -> Result<(), TableDataError> {
        let Self::ProjectionEntries { maximum } = self else {
            return Ok(());
        };
        if demand.column_keys().len() > maximum {
            return Err(TableDataError::new(
                TableErrorKind::BudgetExceeded,
                format!(
                    "demand projection retains {} entries but the source authorizes {maximum}",
                    demand.column_keys().len(),
                ),
            ));
        }
        Ok(())
    }
}

struct DemandSlot<ColumnKey> {
    state: ArcSwap<DemandState<ColumnKey>>,
    notify: Notify,
    retention_policy: TableDemandRetentionPolicy,
    #[cfg(test)]
    before_wait: std::sync::Mutex<Option<BeforeWaitHook>>,
}

#[cfg(test)]
type BeforeWaitHook = Arc<dyn Fn() + Send + Sync>;

impl<ColumnKey> DemandSlot<ColumnKey> {
    fn new(retention_policy: TableDemandRetentionPolicy) -> Arc<Self> {
        Arc::new(Self {
            state: ArcSwap::from_pointee(DemandState::Open(None)),
            notify: Notify::new(),
            retention_policy,
            #[cfg(test)]
            before_wait: std::sync::Mutex::new(None),
        })
    }

    #[cfg(test)]
    fn run_before_wait_hook(&self) {
        let hook = self
            .before_wait
            .lock()
            .expect("demand wait hook mutex poisoned")
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    fn release(&self) {
        loop {
            let current = self.state.load_full();
            if matches!(&*current, DemandState::Released) {
                return;
            }
            let previous = self
                .state
                .compare_and_swap(&current, Arc::new(DemandState::Released));
            if Arc::ptr_eq(&previous, &current) {
                self.notify.notify_waiters();
                return;
            }
        }
    }
}

/// One atomic observation of a source-side demand receiver.
///
/// Retain this value and pass it to [`TableDemandReceiver::wait_for_change`]
/// to wait without a lost wake-up between state observation and async waiter
/// registration.
pub struct TableDemandObservation<ColumnKey> {
    state: Arc<DemandState<ColumnKey>>,
}

impl<ColumnKey> Clone for TableDemandObservation<ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
        }
    }
}

impl<ColumnKey> TableDemandObservation<ColumnKey> {
    pub fn latest(&self) -> Option<Arc<TableViewportDemand<ColumnKey>>> {
        match &*self.state {
            DemandState::Open(latest) => latest.clone(),
            DemandState::Released => None,
        }
    }

    pub fn is_released(&self) -> bool {
        matches!(&*self.state, DemandState::Released)
    }
}

/// Source-side half of the latest-value demand channel.
pub struct TableDemandReceiver<ColumnKey> {
    slot: Arc<DemandSlot<ColumnKey>>,
}

impl<ColumnKey> Clone for TableDemandReceiver<ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            slot: Arc::clone(&self.slot),
        }
    }
}

impl<ColumnKey> TableDemandReceiver<ColumnKey> {
    /// Explicitly close this demand channel from the source side.
    ///
    /// Receiver drop is deliberately not terminal because receivers are
    /// cloneable and some sources discard an unused receiver clone.
    pub fn close(&self) {
        self.slot.release();
    }

    pub fn observe(&self) -> TableDemandObservation<ColumnKey> {
        TableDemandObservation {
            state: self.slot.state.load_full(),
        }
    }

    pub fn latest(&self) -> Option<Arc<TableViewportDemand<ColumnKey>>> {
        self.observe().latest()
    }

    pub fn is_released(&self) -> bool {
        self.observe().is_released()
    }

    /// Wait for state distinct from a prior open observation.
    ///
    /// Release is terminal. Passing a released observation returns it
    /// immediately because a demand channel never reopens.
    pub async fn wait_for_change(
        &self,
        previous: &TableDemandObservation<ColumnKey>,
    ) -> TableDemandObservation<ColumnKey>
    where
        ColumnKey: TableKey,
    {
        if previous.is_released() {
            return previous.clone();
        }
        loop {
            let changed = self.slot.notify.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let current = self.observe();
            if !Arc::ptr_eq(&current.state, &previous.state) {
                return current;
            }
            #[cfg(test)]
            self.slot.run_before_wait_hook();
            changed.await;
        }
    }
}

pub struct TableDemandLease<ColumnKey> {
    slot: Arc<DemandSlot<ColumnKey>>,
}

/// A reference to one published demand state, held by internal benchmarks.
///
/// Each publish retires the lease's previous state. The publishing thread and
/// a source relay that observed that state on a worker release their
/// references in either order, and whichever is last frees the state on its
/// own thread. A benchmark that holds this pin across its measured frame
/// keeps that free out of the frame.
#[cfg(feature = "bench-internals")]
#[must_use = "dropping the pin releases the demand state at once"]
pub struct TableDemandPin {
    _state: Arc<dyn std::any::Any + Send + Sync>,
}

#[cfg(feature = "bench-internals")]
impl<ColumnKey: TableKey> TableDemandLease<ColumnKey> {
    /// Pin the state this lease published last.
    pub(crate) fn pin_current_for_bench(&self) -> TableDemandPin {
        TableDemandPin {
            _state: self.slot.state.load_full(),
        }
    }
}

/// Create the public producer/consumer pair used by third-party table data
/// sources. The lease is UI-owned and the receiver is source-worker-owned.
///
/// The source must choose its retention policy explicitly. This makes an
/// unbounded third-party policy visible at construction rather than silently
/// imposing framework truncation or retaining input before a later rejection.
pub fn table_demand_channel<ColumnKey>(
    retention_policy: TableDemandRetentionPolicy,
) -> (TableDemandLease<ColumnKey>, TableDemandReceiver<ColumnKey>) {
    let slot = DemandSlot::new(retention_policy);
    (
        TableDemandLease {
            slot: Arc::clone(&slot),
        },
        TableDemandReceiver { slot },
    )
}

impl<ColumnKey: TableKey> TableDemandLease<ColumnKey> {
    #[cfg(test)]
    pub(crate) fn latest_for_test(&self) -> Option<Arc<TableViewportDemand<ColumnKey>>> {
        TableDemandReceiver {
            slot: Arc::clone(&self.slot),
        }
        .latest()
    }

    pub fn publish(&self, demand: TableViewportDemand<ColumnKey>) -> Result<(), TableDataError> {
        self.slot.retention_policy.authorize(&demand)?;
        if self.slot.retention_policy == TableDemandRetentionPolicy::Discard {
            loop {
                let current = self.slot.state.load_full();
                if matches!(&*current, DemandState::Released) {
                    return Err(TableDataError::invalid("demand lease was released"));
                }
                let previous = self
                    .slot
                    .state
                    .compare_and_swap(&current, Arc::clone(&current));
                if Arc::ptr_eq(&previous, &current) {
                    return Ok(());
                }
            }
        }
        let demand = Arc::new(demand);
        loop {
            let current = self.slot.state.load_full();
            if matches!(&*current, DemandState::Released) {
                return Err(TableDataError::invalid("demand lease was released"));
            }
            let next = Arc::new(DemandState::Open(Some(Arc::clone(&demand))));
            let previous = self.slot.state.compare_and_swap(&current, next);
            if Arc::ptr_eq(&previous, &current) {
                self.slot.notify.notify_waiters();
                return Ok(());
            }
        }
    }

    pub fn release(&self) {
        self.slot.release();
    }

    /// Atomically clear the latest viewport while keeping the lease reusable.
    /// Sources use this transition to cancel stale speculative work during a
    /// temporary fail-closed presentation.
    pub fn suspend(&self) -> Result<(), TableDataError> {
        if self.slot.retention_policy == TableDemandRetentionPolicy::Discard {
            loop {
                let current = self.slot.state.load_full();
                if matches!(&*current, DemandState::Released) {
                    return Err(TableDataError::invalid("demand lease was released"));
                }
                let previous = self
                    .slot
                    .state
                    .compare_and_swap(&current, Arc::clone(&current));
                if Arc::ptr_eq(&previous, &current) {
                    return Ok(());
                }
            }
        }
        loop {
            let current = self.slot.state.load_full();
            if matches!(&*current, DemandState::Released) {
                return Err(TableDataError::invalid("demand lease was released"));
            }
            let previous = self
                .slot
                .state
                .compare_and_swap(&current, Arc::new(DemandState::Open(None)));
            if Arc::ptr_eq(&previous, &current) {
                self.slot.notify.notify_waiters();
                return Ok(());
            }
        }
    }
}

impl<ColumnKey> Drop for TableDemandLease<ColumnKey> {
    fn drop(&mut self) {
        self.slot.release();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui::composites::AxisRange;
    use smallvec::smallvec;

    use super::*;

    fn cells(columns: core::ops::Range<u64>) -> CellRange {
        CellRange::new(
            AxisRange::from_u64(0, 2).unwrap(),
            AxisRange::from_u64(columns.start, columns.end).unwrap(),
        )
    }

    fn demand(epoch: u64) -> TableViewportDemand<u64> {
        let visible =
            TableDemandWindow::new(DemandPriority::Visible, smallvec![cells(0..1)]).unwrap();
        let overscan =
            TableDemandWindow::new(DemandPriority::Overscan, smallvec![cells(0..2)]).unwrap();
        let predicted =
            TableDemandWindow::new(DemandPriority::Predicted, smallvec![cells(0..3)]).unwrap();
        TableViewportDemand::new(
            epoch,
            0,
            visible,
            overscan,
            predicted,
            Arc::from([(TableIndex::ZERO, 0)]),
        )
        .unwrap()
    }

    #[test]
    fn compatible_adjacent_rectangles_normalize_to_one_union_region() {
        let window =
            TableDemandWindow::new(DemandPriority::Visible, smallvec![cells(0..2), cells(2..5)])
                .unwrap();
        assert_eq!(window.regions(), &[cells(0..5)]);
    }

    #[test]
    fn three_rectangles_normalize_while_malformed_or_four_region_unions_are_rejected() {
        let reversed =
            TableDemandWindow::new(DemandPriority::Visible, smallvec![cells(4..6), cells(0..2)]);
        assert!(reversed.is_err());

        let overlapping =
            TableDemandWindow::new(DemandPriority::Visible, smallvec![cells(0..4), cells(3..6)]);
        assert!(overlapping.is_err());

        let empty = CellRange::new(
            AxisRange::from_u64(0, 0).unwrap(),
            AxisRange::from_u64(0, 1).unwrap(),
        );
        assert!(TableDemandWindow::new(DemandPriority::Visible, smallvec![empty]).is_err());

        let three = TableDemandWindow::new(
            DemandPriority::Visible,
            smallvec![cells(0..1), cells(2..3), cells(4..5)],
        )
        .unwrap();
        assert_eq!(three.regions().len(), 3);

        let chained = TableDemandWindow::new(
            DemandPriority::Visible,
            smallvec![cells(0..1), cells(1..2), cells(2..3)],
        )
        .unwrap();
        assert_eq!(chained.regions(), &[cells(0..3)]);

        assert!(
            TableDemandWindow::new(
                DemandPriority::Visible,
                smallvec![cells(0..1), cells(2..3), cells(4..5), cells(6..7)],
            )
            .is_err()
        );
    }

    #[cfg(feature = "bench-internals")]
    #[test]
    fn a_bench_pin_keeps_the_retired_demand_alive_until_it_drops() {
        let (lease, receiver) = table_demand_channel(TableDemandRetentionPolicy::Unbounded);
        lease.publish(demand(1)).unwrap();
        let first = Arc::downgrade(&receiver.latest().unwrap());
        let pin = lease.pin_current_for_bench();

        lease.publish(demand(2)).unwrap();
        assert_eq!(receiver.latest().unwrap().epoch(), 2);
        assert!(first.upgrade().is_some());

        drop(pin);
        assert!(first.upgrade().is_none());
    }

    #[test]
    fn malformed_nested_demand_is_unrepresentable_and_latest_stays_valid() {
        let (lease, receiver) = table_demand_channel(TableDemandRetentionPolicy::Unbounded);
        lease.publish(demand(1)).unwrap();
        let malformed = TableViewportDemand::new(
            2,
            0,
            TableDemandWindow::new(DemandPriority::Visible, smallvec![cells(5..6)]).unwrap(),
            TableDemandWindow::new(DemandPriority::Overscan, smallvec![cells(0..2)]).unwrap(),
            TableDemandWindow::new(DemandPriority::Predicted, smallvec![cells(0..3)]).unwrap(),
            Arc::<[(TableIndex, u64)]>::from([]),
        );
        assert!(malformed.is_err());
        assert_eq!(receiver.latest().unwrap().epoch(), 1);
    }

    #[test]
    fn suspended_demand_clears_latest_without_releasing_the_reusable_lease() {
        let (lease, receiver) = table_demand_channel(TableDemandRetentionPolicy::Unbounded);
        lease.publish(demand(1)).unwrap();
        assert_eq!(receiver.latest().unwrap().epoch(), 1);

        lease.suspend().unwrap();
        assert!(receiver.latest().is_none());
        assert!(!receiver.is_released());

        lease.publish(demand(2)).unwrap();
        assert_eq!(receiver.latest().unwrap().epoch(), 2);
    }

    #[test]
    fn discard_retention_policy_accepts_without_retaining_or_notifying() {
        let (lease, receiver) = table_demand_channel(TableDemandRetentionPolicy::Discard);
        let before = receiver.observe();

        lease
            .publish(demand(1))
            .expect("demand-agnostic source accepts ignored publication");

        let after = receiver.observe();
        assert!(after.latest().is_none());
        assert!(Arc::ptr_eq(&before.state, &after.state));
    }

    #[test]
    fn duplicate_stable_keys_are_rejected_in_the_bounded_projection() {
        let visible =
            TableDemandWindow::new(DemandPriority::Visible, smallvec![cells(0..2)]).unwrap();
        let overscan =
            TableDemandWindow::new(DemandPriority::Overscan, smallvec![cells(0..2)]).unwrap();
        let predicted =
            TableDemandWindow::new(DemandPriority::Predicted, smallvec![cells(0..3)]).unwrap();
        assert!(
            TableViewportDemand::new(
                1,
                0,
                visible,
                overscan,
                predicted,
                Arc::from([(TableIndex::ZERO, 7_u64), (TableIndex::new(1), 7_u64)]),
            )
            .is_err()
        );
    }

    #[test]
    fn motion_validation_rejects_nonfinite_and_direction_mismatch() {
        assert!(
            demand(1)
                .with_motion(
                    DemandDirection::Positive,
                    f64::NAN,
                    DemandDirection::Stationary,
                    0.0,
                )
                .is_err()
        );
        assert!(
            demand(1)
                .with_motion(
                    DemandDirection::Negative,
                    1.0,
                    DemandDirection::Stationary,
                    0.0,
                )
                .is_err()
        );
        assert!(
            demand(1)
                .with_motion(
                    DemandDirection::Negative,
                    -1.0,
                    DemandDirection::Positive,
                    2.0,
                )
                .is_ok()
        );
    }

    #[test]
    fn containment_uses_normalized_region_unions_not_equal_region_counts() {
        let visible = TableDemandWindow::new(
            DemandPriority::Visible,
            smallvec![cells(0..2), cells(900_000..900_010)],
        )
        .unwrap();
        let bounding_overscan =
            TableDemandWindow::new(DemandPriority::Overscan, smallvec![cells(0..900_012)]).unwrap();
        let bounding_predicted =
            TableDemandWindow::new(DemandPriority::Predicted, smallvec![cells(0..900_020)])
                .unwrap();
        assert!(
            TableViewportDemand::<u64>::new(
                1,
                0,
                visible.clone(),
                bounding_overscan,
                bounding_predicted,
                Arc::from([]),
            )
            .is_ok()
        );

        let overscan = TableDemandWindow::new(
            DemandPriority::Overscan,
            smallvec![cells(0..2), cells(899_999..900_012)],
        )
        .unwrap();
        let predicted = TableDemandWindow::new(
            DemandPriority::Predicted,
            smallvec![cells(0..2), cells(899_998..900_020)],
        )
        .unwrap();
        assert!(
            TableViewportDemand::<u64>::new(1, 0, visible, overscan, predicted, Arc::from([]),)
                .is_ok()
        );
    }

    #[test]
    fn containment_accepts_coverage_split_across_an_l_shaped_outer_union() {
        let left = CellRange::new(
            AxisRange::from_u64(0, 2).unwrap(),
            AxisRange::from_u64(0, 1).unwrap(),
        );
        let top_right = CellRange::new(
            AxisRange::from_u64(0, 1).unwrap(),
            AxisRange::from_u64(1, 2).unwrap(),
        );
        let top = CellRange::new(
            AxisRange::from_u64(0, 1).unwrap(),
            AxisRange::from_u64(0, 2).unwrap(),
        );
        let visible = TableDemandWindow::new(DemandPriority::Visible, smallvec![top]).unwrap();
        let overscan =
            TableDemandWindow::new(DemandPriority::Overscan, smallvec![left, top_right]).unwrap();
        let predicted =
            TableDemandWindow::new(DemandPriority::Predicted, smallvec![left, top_right]).unwrap();

        assert!(
            TableViewportDemand::<u64>::new(1, 0, visible, overscan, predicted, Arc::from([]),)
                .is_ok(),
        );
    }

    #[test]
    fn containment_rejects_the_uncovered_corner_of_an_l_shaped_union() {
        let left = CellRange::new(
            AxisRange::from_u64(0, 2).unwrap(),
            AxisRange::from_u64(0, 1).unwrap(),
        );
        let top_right = CellRange::new(
            AxisRange::from_u64(0, 1).unwrap(),
            AxisRange::from_u64(1, 2).unwrap(),
        );
        let square = CellRange::new(
            AxisRange::from_u64(0, 2).unwrap(),
            AxisRange::from_u64(0, 2).unwrap(),
        );
        assert!(!window_contains(&[left, top_right], &[square]));
    }

    fn assert_send<T: Send>(_: T) {}

    #[test]
    fn wait_for_change_future_is_send_for_table_keys() {
        let (_lease, receiver) = table_demand_channel::<u64>(TableDemandRetentionPolicy::Unbounded);
        let previous = receiver.observe();
        assert_send(receiver.wait_for_change(&previous));
    }

    #[tokio::test]
    async fn publish_between_state_recheck_and_wait_is_observed() {
        let (lease, receiver) = table_demand_channel::<u64>(TableDemandRetentionPolicy::Unbounded);
        let lease = Arc::new(lease);
        let previous = receiver.observe();
        let lease_for_hook = Arc::downgrade(&lease);
        *receiver
            .slot
            .before_wait
            .lock()
            .expect("demand wait hook mutex poisoned") = Some(Arc::new(move || {
            lease_for_hook
                .upgrade()
                .expect("test must retain demand lease")
                .publish(demand(7))
                .expect("open demand lease must publish");
        }));
        let changed = tokio::time::timeout(
            Duration::from_millis(100),
            receiver.wait_for_change(&previous),
        )
        .await
        .expect("publish notification must not be lost");
        assert_eq!(changed.latest().expect("published demand").epoch(), 7);
    }

    #[tokio::test]
    async fn release_between_state_recheck_and_wait_is_observed() {
        let (lease, receiver) = table_demand_channel::<u64>(TableDemandRetentionPolicy::Unbounded);
        let previous = receiver.observe();
        let slot = Arc::downgrade(&receiver.slot);
        *receiver
            .slot
            .before_wait
            .lock()
            .expect("demand wait hook mutex poisoned") = Some(Arc::new(move || {
            slot.upgrade()
                .expect("receiver must retain demand slot")
                .release();
        }));
        let changed = tokio::time::timeout(
            Duration::from_millis(100),
            receiver.wait_for_change(&previous),
        )
        .await
        .expect("release notification must not be lost");
        assert!(changed.is_released());
        drop(lease);
    }

    #[test]
    fn stale_publish_compare_exchange_cannot_cross_release() {
        let (lease, receiver) = table_demand_channel::<u64>(TableDemandRetentionPolicy::Unbounded);
        let observed = lease.slot.state.load_full();
        lease.release();
        let actual = lease
            .slot
            .state
            .compare_and_swap(&observed, Arc::new(DemandState::Open(None)));
        assert!(!Arc::ptr_eq(&actual, &observed));
        assert!(receiver.is_released());
        assert!(receiver.latest().is_none());
    }
}
