use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use kui::composites::{AxisGeometryError, AxisRange, TableIndex};
use rustc_hash::FxHashSet;

use super::TableDataError;
use super::slot_map::SlotMap;

pub(crate) const COLUMN_EXTENT_EPSILON: f64 = f32::MIN_POSITIVE as f64;
pub(crate) const COLUMN_EXTENT_MAX: f64 = f32::MAX as f64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ColumnPolicy {
    Fixed { width: f64 },
    Flex { weight: f64, min: f64 },
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct SlotId(u64);

impl SlotId {
    pub(crate) const fn new(value: u64) -> Self {
        Self(value)
    }

    pub(crate) const fn get(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
/// Structural test diagnostics, not a wall-clock or allocation counter.
///
/// With `Ho/Hp/He/Hi` denoting the reported order, policy, event, and
/// per-coordinate identity heights, and `Lw/Hw` the wavelet level count and
/// maximum rope height: reorder is `O(Ho)` plus at most four rope edits of
/// `O(Lw * Hw * 64)` (64 is the leaf capacity); policy replacement is
/// `O(Ho + Hp + 4 * (He + Hi) + Lw * Hw * 64)`. Each repaired order slot also
/// performs two fixed-depth (16-level) radix-map writes.
pub(crate) struct ColumnIndexDiagnostics {
    /// Height of the persistent display-order AVL.
    pub(crate) order_height: u16,
    /// Distinct display-order AVL slots rebuilt by the last mutation.
    pub(crate) last_rebuilt_order_nodes: usize,
    pub(crate) policy_totals_height: u16,
    pub(crate) event_height: u16,
    pub(crate) max_event_identity_height: u16,
    pub(crate) wavelet_levels: usize,
    pub(crate) max_wavelet_rope_height: u16,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ColumnStorageDiagnostics {
    /// Current-root structural nodes across the order, radix maps, policy
    /// totals, event topologies, and wavelet ropes. Shared historical nodes are
    /// intentionally excluded.
    pub(crate) storage_nodes: usize,
    /// Sum of entries stored by all wavelet levels (sequence length × levels).
    pub(crate) wavelet_stored_level_entries: u64,
}

#[derive(Clone)]
pub(crate) struct ColumnIndex {
    order: OrderIndex,
    catalog: Arc<BTreeSet<FlexIdentity>>,
    geometry: GeometryIndex,
    #[cfg(test)]
    diagnostics: ColumnIndexDiagnostics,
}

impl std::fmt::Debug for ColumnIndex {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("ColumnIndex");
        debug.field("count", &self.count());
        #[cfg(test)]
        debug.field("diagnostics", &self.diagnostics);
        debug.finish_non_exhaustive()
    }
}

impl ColumnIndex {
    #[cfg(test)]
    pub(crate) fn build(policies: Vec<ColumnPolicy>) -> Result<Self, TableDataError> {
        Self::build_with_catalog(policies.clone(), policies)
    }

    pub(crate) fn build_with_catalog(
        policies: Vec<ColumnPolicy>,
        catalog_policies: Vec<ColumnPolicy>,
    ) -> Result<Self, TableDataError> {
        let count = u64::try_from(policies.len())
            .map_err(|_| invalid("column policy count exceeds the u64 index domain"))?;
        let mut catalog = BTreeSet::new();
        for policy in catalog_policies {
            let canonical = CanonicalPolicy::new(policy)?;
            if let Some(identity) = canonical.flex_identity() {
                catalog.insert(identity);
            }
        }
        let mut entries = Vec::with_capacity(policies.len());
        for (index, policy) in policies.into_iter().enumerate() {
            let canonical = CanonicalPolicy::new(policy)?;
            if let Some(identity) = canonical.flex_identity()
                && !catalog.contains(&identity)
            {
                return Err(invalid(
                    "effective flex policy is absent from the immutable schema catalog",
                ));
            }
            let slot = u64::try_from(index)
                .map(SlotId::new)
                .map_err(|_| invalid("column slot exceeds the u64 index domain"))?;
            entries.push(OrderEntry {
                slot,
                policy: canonical,
            });
        }
        let root = build_balanced(&entries)?;
        let order = OrderIndex::from_root(root, count)?;
        let geometry = GeometryIndex::build(&entries, &catalog)?;
        Ok(Self {
            #[cfg(test)]
            diagnostics: column_index_diagnostics(&order, &geometry, 0),
            order,
            catalog: Arc::new(catalog),
            geometry,
        })
    }

    pub(crate) fn count(&self) -> TableIndex {
        TableIndex::new(self.order.count)
    }

    pub(crate) fn slot_at(&self, index: TableIndex) -> Option<SlotId> {
        self.order.select(index.get()).map(|entry| entry.slot)
    }

    pub(crate) fn rank_of(&self, slot: SlotId) -> Option<TableIndex> {
        self.order.rank_of(slot).map(TableIndex::new)
    }

    #[cfg(test)]
    pub(crate) fn policy(&self, slot: SlotId) -> Option<ColumnPolicy> {
        self.order.node(slot).map(|node| node.policy.public)
    }

    pub(crate) fn move_before(
        &self,
        slot: SlotId,
        before: Option<SlotId>,
    ) -> Result<Self, TableDataError> {
        let from = self
            .order
            .rank_of(slot)
            .ok_or_else(|| invalid("move references an unknown column slot"))?;
        let moved_policy = self
            .order
            .node(slot)
            .ok_or_else(|| invalid("move references an unknown column slot"))?
            .policy;
        let old_flex_rank = if moved_policy.is_flex() {
            Some(self.order.flex_prefix(from)?.0)
        } else {
            None
        };
        let target = match before {
            Some(before) => self
                .order
                .rank_of(before)
                .ok_or_else(|| invalid("move target references an unknown column slot"))?,
            None => self.order.count,
        };
        if before == Some(slot)
            || (target > from && target == from + 1)
            || (before.is_none() && from + 1 == self.order.count)
        {
            return Ok(self.with_update_diagnostics(0));
        }

        let mut dirty = FxHashSet::default();
        let (without, entry) = remove_at(self.order.root.clone(), from, &mut dirty)?;
        let adjusted = if target > from { target - 1 } else { target };
        let root = insert_at(without, adjusted, entry, &mut dirty)?;
        let order = self.order.with_root(root, &dirty)?;
        let geometry = if let Some(old_flex_rank) = old_flex_rank {
            let new_rank = order
                .rank_of(slot)
                .ok_or_else(|| invalid("moved column disappeared from order index"))?;
            let new_flex_rank = order.flex_prefix(new_rank)?.0;
            self.geometry.move_flex(old_flex_rank, new_flex_rank)?
        } else {
            self.geometry.clone()
        };
        Ok(Self {
            #[cfg(test)]
            diagnostics: column_index_diagnostics(&order, &geometry, dirty.len()),
            order,
            catalog: Arc::clone(&self.catalog),
            geometry,
        })
    }

    pub(crate) fn update_policy(
        &self,
        slot: SlotId,
        policy: ColumnPolicy,
    ) -> Result<Self, TableDataError> {
        let rank = self
            .order
            .rank_of(slot)
            .ok_or_else(|| invalid("policy update references an unknown column slot"))?;
        let policy = CanonicalPolicy::new(policy)?;
        if let Some(identity) = policy.flex_identity()
            && !self.catalog.contains(&identity)
        {
            return Err(invalid(
                "flex policy update is absent from the immutable schema catalog",
            ));
        }
        if self
            .order
            .node(slot)
            .is_some_and(|node| node.policy == policy)
        {
            return Ok(self.with_update_diagnostics(0));
        }
        let old_policy = self
            .order
            .node(slot)
            .ok_or_else(|| invalid("policy update references an unknown column slot"))?
            .policy;
        let flex_rank = self.order.flex_prefix(rank)?.0;
        let mut dirty = FxHashSet::default();
        let root = update_at(self.order.root.clone(), rank, policy, &mut dirty)?;
        let order = self.order.with_root(root, &dirty)?;
        let geometry = self.geometry.update(slot, old_policy, policy, flex_rank)?;
        Ok(Self {
            #[cfg(test)]
            diagnostics: column_index_diagnostics(&order, &geometry, dirty.len()),
            order,
            catalog: Arc::clone(&self.catalog),
            geometry,
        })
    }

    pub(crate) fn fixed_and_min_total(&self) -> f64 {
        self.geometry.totals.fixed_and_min_total()
    }

    pub(crate) fn flex_weight_total(&self) -> f64 {
        self.geometry.totals.flex_weight_sum()
    }

    #[cfg(test)]
    pub(crate) const fn diagnostics(&self) -> ColumnIndexDiagnostics {
        self.diagnostics
    }

    /// Performs an explicit current-root storage walk. Unlike `diagnostics`,
    /// this is intentionally linear in the stored topology and must stay off
    /// mutation and frame paths.
    #[cfg(test)]
    pub(crate) fn storage_diagnostics(&self) -> ColumnStorageDiagnostics {
        ColumnStorageDiagnostics {
            storage_nodes: self
                .order
                .storage_nodes()
                .saturating_add(self.geometry.totals.storage_nodes())
                .saturating_add(self.geometry.events.storage_nodes())
                .saturating_add(self.geometry.wavelet.storage_nodes()),
            wavelet_stored_level_entries: self.geometry.wavelet.stored_level_entries(),
        }
    }

    #[cfg(test)]
    fn with_update_diagnostics(&self, last_rebuilt_order_nodes: usize) -> Self {
        let mut clone = self.clone();
        clone.diagnostics =
            column_index_diagnostics(&clone.order, &clone.geometry, last_rebuilt_order_nodes);
        clone
    }

    #[cfg(not(test))]
    fn with_update_diagnostics(&self, _last_rebuilt_order_nodes: usize) -> Self {
        self.clone()
    }

    pub(crate) fn solve(&self, constraint: f64) -> Result<SolvedColumnLayout, TableDataError> {
        if !constraint.is_finite() || constraint < 0.0 {
            return Err(invalid(
                "column layout constraint must be finite and nonnegative",
            ));
        }
        let solved = self.geometry.solve(constraint)?;
        Ok(SolvedColumnLayout {
            count: self.count(),
            flex_state: solved.flex_state,
            total: solved.total,
            order: self.order.clone(),
            wavelet: self.geometry.wavelet.clone(),
            event_keys: Arc::clone(&self.geometry.events.keys),
            #[cfg(any(test, feature = "test-introspection"))]
            diagnostics: SolvedLayoutDiagnostics {
                solve_nodes: solved.work,
            },
        })
    }

    #[cfg(test)]
    fn validate_invariants(&self) -> Result<(), String> {
        self.order.validate()
    }
}

#[derive(Clone)]
pub(crate) struct SolvedColumnLayout {
    count: TableIndex,
    flex_state: FlexSolveState,
    total: f64,
    order: OrderIndex,
    wavelet: WeightedWavelet,
    event_keys: Arc<[u64]>,
    #[cfg(any(test, feature = "test-introspection"))]
    diagnostics: SolvedLayoutDiagnostics,
}

impl std::fmt::Debug for SolvedColumnLayout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("SolvedColumnLayout");
        debug
            .field("count", &self.count)
            .field("flex_state", &self.flex_state)
            .field("total", &self.total);
        #[cfg(any(test, feature = "test-introspection"))]
        debug.field("diagnostics", &self.diagnostics);
        debug.finish_non_exhaustive()
    }
}

#[cfg(any(test, feature = "test-introspection"))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SolvedLayoutDiagnostics {
    pub(crate) solve_nodes: usize,
}

impl SolvedColumnLayout {
    pub(crate) const fn total_extent(&self) -> f64 {
        self.total
    }

    pub(crate) fn range_extent(&self, range: AxisRange) -> Result<f64, AxisGeometryError> {
        self.range_extent_core(range).map(|(extent, _)| extent)
    }

    #[cfg(any(test, feature = "test-introspection"))]
    pub(crate) fn range_extent_with_work(
        &self,
        range: AxisRange,
    ) -> Result<(f64, usize), AxisGeometryError> {
        self.range_extent_core(range)
    }

    fn range_extent_core(&self, range: AxisRange) -> Result<(f64, usize), AxisGeometryError> {
        if range.end_exclusive() < range.start() || range.end_exclusive() > self.count {
            return Err(AxisGeometryError::InvalidRange);
        }
        if range.is_empty() {
            return Ok((0.0, 1));
        }
        if range.start() == TableIndex::ZERO && range.end_exclusive() == self.count {
            return Ok((self.total, 1));
        }
        let (base, mut work) = self
            .order
            .range_aggregate(range.start().get(), range.end_exclusive().get())?;
        let lambda = match self.flex_state {
            FlexSolveState::Floor => {
                return Ok((
                    base.floor_sum
                        .to_f64()
                        .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
                    work,
                ));
            }
            FlexSolveState::Capacity => {
                let extent = base
                    .fixed_sum
                    .checked_add(
                        exact_capacity(base.flex_count)
                            .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
                    )
                    .and_then(ExactScalar::to_f64)
                    .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
                return Ok((extent, work));
            }
            FlexSolveState::Interior { lambda } => lambda,
        };
        if base.flex_count == 0 {
            return Ok((
                base.fixed_sum
                    .to_f64()
                    .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
                work,
            ));
        }
        let (flex_before, prefix_work) = self.order.range_aggregate(0, range.start().get())?;
        work = work.saturating_add(prefix_work);
        let event_start = flex_before
            .flex_count
            .checked_mul(2)
            .ok_or(AxisGeometryError::IndexOverflow)?;
        let event_end = event_start
            .checked_add(
                base.flex_count
                    .checked_mul(2)
                    .ok_or(AxisGeometryError::IndexOverflow)?,
            )
            .ok_or(AxisGeometryError::IndexOverflow)?;
        let after = self
            .event_keys
            .partition_point(|key| *key <= lambda.to_bits());
        if after == 0 {
            return Ok((
                base.floor_sum
                    .to_f64()
                    .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
                work,
            ));
        }
        let coordinate = u64::try_from(after - 1).map_err(|_| AxisGeometryError::IndexOverflow)?;
        let (delta, wavelet_work) = self.wavelet.query_le(event_start, event_end, coordinate)?;
        work = work.saturating_add(wavelet_work);
        let extent = flex_extent_for_range(base, lambda, delta)?;
        if !extent.is_finite() || extent <= 0.0 {
            return Err(AxisGeometryError::UnrepresentableDistance);
        }
        Ok((extent, work))
    }

    #[cfg(any(test, feature = "test-introspection"))]
    pub(crate) const fn diagnostics(&self) -> SolvedLayoutDiagnostics {
        self.diagnostics
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CanonicalPolicy {
    public: ColumnPolicy,
    floor: f64,
    flex_weight: f64,
    lower_key: u64,
    upper_key: u64,
}

impl CanonicalPolicy {
    fn new(policy: ColumnPolicy) -> Result<Self, TableDataError> {
        match policy {
            ColumnPolicy::Fixed { width } => {
                if !width.is_finite() || width <= 0.0 {
                    return Err(invalid("fixed width must be finite and positive"));
                }
                let width = f64::from(width.clamp(COLUMN_EXTENT_EPSILON, COLUMN_EXTENT_MAX) as f32);
                Ok(Self {
                    public: ColumnPolicy::Fixed { width },
                    floor: width,
                    flex_weight: 0.0,
                    lower_key: 0,
                    upper_key: 0,
                })
            }
            ColumnPolicy::Flex { weight, min } => {
                if !weight.is_finite() || weight <= 0.0 || !min.is_finite() || min < 0.0 {
                    return Err(invalid(
                        "flex weight must be finite and positive and minimum finite and nonnegative",
                    ));
                }
                let weight =
                    f64::from(weight.clamp(COLUMN_EXTENT_EPSILON, COLUMN_EXTENT_MAX) as f32);
                let min = f64::from(min.clamp(COLUMN_EXTENT_EPSILON, COLUMN_EXTENT_MAX) as f32);
                let lower_key = directed_threshold(min, weight)?.to_bits();
                let upper_key = directed_threshold(COLUMN_EXTENT_MAX, weight)?.to_bits();
                Ok(Self {
                    public: ColumnPolicy::Flex { weight, min },
                    floor: min,
                    flex_weight: weight,
                    lower_key,
                    upper_key,
                })
            }
        }
    }

    fn flex_identity(self) -> Option<FlexIdentity> {
        (self.flex_weight > 0.0).then_some(FlexIdentity {
            weight_bits: self.flex_weight.to_bits(),
            floor_bits: self.floor.to_bits(),
            lower_key: self.lower_key,
            upper_key: self.upper_key,
        })
    }

    fn is_flex(self) -> bool {
        self.flex_weight > 0.0
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct FlexIdentity {
    weight_bits: u64,
    floor_bits: u64,
    lower_key: u64,
    upper_key: u64,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum EventKind {
    Lower,
    Upper,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct EventContributionKey {
    identity: FlexIdentity,
    kind: EventKind,
}

impl EventContributionKey {
    fn for_policy(policy: CanonicalPolicy) -> Result<[Self; 2], TableDataError> {
        let identity = policy
            .flex_identity()
            .ok_or_else(|| invalid("fixed policy has no flex event contribution"))?;
        Ok([
            Self {
                identity,
                kind: EventKind::Lower,
            },
            Self {
                identity,
                kind: EventKind::Upper,
            },
        ])
    }

    const fn event_key(self) -> u64 {
        match self.kind {
            EventKind::Lower => self.identity.lower_key,
            EventKind::Upper => self.identity.upper_key,
        }
    }

    fn unit_delta(self) -> Result<EventDelta, TableDataError> {
        let weight = ExactScalar::from_canonical(f64::from_bits(self.identity.weight_bits))
            .map_err(invalid)?;
        Ok(match self.kind {
            EventKind::Lower => EventDelta {
                lower_weight: weight,
                lower_floor: ExactScalar::from_canonical(f64::from_bits(self.identity.floor_bits))
                    .map_err(invalid)?,
                ..EventDelta::default()
            },
            EventKind::Upper => EventDelta {
                upper_weight: weight,
                upper_count: 1,
                ..EventDelta::default()
            },
        })
    }
}

pub(crate) fn directed_threshold(bound: f64, weight: f64) -> Result<f64, TableDataError> {
    let mut threshold = bound / weight;
    if !threshold.is_finite() || threshold < 0.0 {
        return Err(invalid("flex breakpoint is not representable"));
    }
    let mut reached_bound = false;
    for _ in 0..8 {
        if threshold * weight >= bound {
            reached_bound = true;
            break;
        }
        threshold = next_up(threshold);
        if !threshold.is_finite() {
            return Err(invalid("flex breakpoint is not representable"));
        }
    }
    if !reached_bound {
        return Err(invalid(
            "flex breakpoint rounding did not converge within eight ULPs",
        ));
    }
    for _ in 0..8 {
        let previous = next_down(threshold);
        if previous < 0.0 || previous * weight < bound {
            return Ok(threshold);
        }
        threshold = previous;
    }
    Err(invalid(
        "flex breakpoint minimality did not converge within eight ULPs",
    ))
}

fn next_up(value: f64) -> f64 {
    if value == f64::INFINITY {
        value
    } else if value == -0.0 {
        f64::from_bits(1)
    } else if value >= 0.0 {
        f64::from_bits(value.to_bits() + 1)
    } else {
        f64::from_bits(value.to_bits() - 1)
    }
}

fn next_down(value: f64) -> f64 {
    if value == f64::NEG_INFINITY {
        value
    } else if value == 0.0 {
        -f64::from_bits(1)
    } else if value > 0.0 {
        f64::from_bits(value.to_bits() - 1)
    } else {
        f64::from_bits(value.to_bits() + 1)
    }
}

#[derive(Clone)]
struct GeometryIndex {
    totals: PolicyTotals,
    events: EventTree,
    wavelet: WeightedWavelet,
}

#[derive(Clone, Copy)]
struct GlobalSolve {
    flex_state: FlexSolveState,
    total: f64,
    #[cfg(any(test, feature = "test-introspection"))]
    work: usize,
}

#[derive(Clone, Copy, Debug)]
enum FlexSolveState {
    Floor,
    Interior { lambda: f64 },
    Capacity,
}

impl GeometryIndex {
    fn build(
        entries: &[OrderEntry],
        catalog: &BTreeSet<FlexIdentity>,
    ) -> Result<Self, TableDataError> {
        let policies: Vec<_> = entries.iter().map(|entry| entry.policy).collect();
        let events = EventTree::build(&policies, catalog)?;
        let mut points = Vec::new();
        for policy in policies.iter().copied().filter(|policy| policy.is_flex()) {
            points.extend(events.points_for(policy)?);
        }
        Ok(Self {
            totals: PolicyTotals::build(&policies)?,
            wavelet: WeightedWavelet::build(points, events.keys.len())?,
            events,
        })
    }

    fn update(
        &self,
        slot: SlotId,
        old: CanonicalPolicy,
        new: CanonicalPolicy,
        flex_rank: u64,
    ) -> Result<Self, TableDataError> {
        let mut wavelet = self.wavelet.clone();
        let position = flex_rank
            .checked_mul(2)
            .ok_or_else(|| invalid("flex event position exhausted"))?;
        if old.is_flex() {
            let (without_lower, _) = wavelet.remove(position)?;
            let (without_pair, _) = without_lower.remove(position)?;
            wavelet = without_pair;
        }
        if new.is_flex() {
            let [lower, upper] = self.events.points_for(new)?;
            wavelet = wavelet.insert(position, lower)?;
            wavelet = wavelet.insert(
                position
                    .checked_add(1)
                    .ok_or_else(|| invalid("flex event position exhausted"))?,
                upper,
            )?;
        }
        Ok(Self {
            totals: self.totals.update(slot.get(), new)?,
            events: self.events.replace(old, new)?,
            wavelet,
        })
    }

    fn move_flex(&self, from: u64, to: u64) -> Result<Self, TableDataError> {
        if from == to {
            return Ok(self.clone());
        }
        let from = from
            .checked_mul(2)
            .ok_or_else(|| invalid("flex move position exhausted"))?;
        let to = to
            .checked_mul(2)
            .ok_or_else(|| invalid("flex move position exhausted"))?;
        let (without_lower, lower) = self.wavelet.remove(from)?;
        let (without_pair, upper) = without_lower.remove(from)?;
        let with_lower = without_pair.insert(to, lower)?;
        let wavelet = with_lower.insert(
            to.checked_add(1)
                .ok_or_else(|| invalid("flex move position exhausted"))?,
            upper,
        )?;
        Ok(Self {
            totals: self.totals.clone(),
            events: self.events.clone(),
            wavelet,
        })
    }

    fn solve(&self, constraint: f64) -> Result<GlobalSolve, TableDataError> {
        let fixed_exact = self.totals.aggregate.fixed_sum;
        let floor_exact = self.totals.aggregate.flex_floor_sum;
        let capacity_exact = exact_capacity(self.totals.aggregate.flex_count).map_err(invalid)?;
        let fixed = fixed_exact.to_f64().map_err(invalid)?;
        let floor = floor_exact.to_f64().map_err(invalid)?;
        let capacity = capacity_exact.to_f64().map_err(invalid)?;
        if self.totals.aggregate.flex_count == 0 {
            return Ok(GlobalSolve {
                flex_state: FlexSolveState::Floor,
                total: fixed,
                #[cfg(any(test, feature = "test-introspection"))]
                work: 1,
            });
        }
        let requested = (constraint - fixed).max(0.0).max(floor).min(capacity);
        let (flex_state, flex_total, work) = if requested <= floor {
            (FlexSolveState::Floor, floor, 1)
        } else if requested >= capacity {
            (FlexSolveState::Capacity, capacity, 1)
        } else {
            let (lambda, work) = self.events.solve_lambda(
                floor_exact,
                self.totals.aggregate.flex_count,
                requested,
            )?;
            (
                FlexSolveState::Interior { lambda },
                self.events
                    .evaluate(floor_exact, self.totals.aggregate.flex_count, lambda)?,
                work,
            )
        };
        #[cfg(not(any(test, feature = "test-introspection")))]
        let _ = work;
        let total = match flex_state {
            FlexSolveState::Floor => fixed_exact
                .checked_add(floor_exact)
                .and_then(ExactScalar::to_f64)
                .map_err(invalid)?,
            FlexSolveState::Capacity => fixed_exact
                .checked_add(capacity_exact)
                .and_then(ExactScalar::to_f64)
                .map_err(invalid)?,
            FlexSolveState::Interior { .. } => checked_sum([fixed, flex_total])?,
        };
        Ok(GlobalSolve {
            flex_state,
            total,
            #[cfg(any(test, feature = "test-introspection"))]
            work,
        })
    }
}

#[cfg(test)]
fn column_index_diagnostics(
    order: &OrderIndex,
    geometry: &GeometryIndex,
    last_rebuilt_order_nodes: usize,
) -> ColumnIndexDiagnostics {
    ColumnIndexDiagnostics {
        order_height: order.height(),
        last_rebuilt_order_nodes,
        policy_totals_height: geometry.totals.height(),
        event_height: geometry.events.height(),
        max_event_identity_height: geometry.events.max_identity_height(),
        wavelet_levels: geometry.wavelet.level_count(),
        max_wavelet_rope_height: geometry.wavelet.max_rope_height(),
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct PolicyAggregate {
    fixed_sum: ExactScalar,
    flex_floor_sum: ExactScalar,
    flex_weight_sum: ExactScalar,
    flex_count: u64,
}

impl PolicyAggregate {
    fn from_policy(policy: CanonicalPolicy) -> Result<Self, TableDataError> {
        if policy.is_flex() {
            Ok(Self {
                fixed_sum: ExactScalar::default(),
                flex_floor_sum: ExactScalar::from_canonical(policy.floor).map_err(invalid)?,
                flex_weight_sum: ExactScalar::from_canonical(policy.flex_weight)
                    .map_err(invalid)?,
                flex_count: 1,
            })
        } else {
            Ok(Self {
                fixed_sum: ExactScalar::from_canonical(policy.floor).map_err(invalid)?,
                ..Self::default()
            })
        }
    }

    fn combine(left: Self, right: Self) -> Result<Self, TableDataError> {
        Ok(Self {
            fixed_sum: left
                .fixed_sum
                .checked_add(right.fixed_sum)
                .map_err(invalid)?,
            flex_floor_sum: left
                .flex_floor_sum
                .checked_add(right.flex_floor_sum)
                .map_err(invalid)?,
            flex_weight_sum: left
                .flex_weight_sum
                .checked_add(right.flex_weight_sum)
                .map_err(invalid)?,
            flex_count: left
                .flex_count
                .checked_add(right.flex_count)
                .ok_or_else(|| invalid("column flex count exhausted"))?,
        })
    }
}

#[derive(Clone)]
struct PolicyTotals {
    root: Option<Arc<PolicyTotalsNode>>,
    count: u64,
    aggregate: PolicyAggregate,
}

#[derive(Clone)]
struct PolicyTotalsNode {
    start: u64,
    end: u64,
    aggregate: PolicyAggregate,
    left: Option<Arc<PolicyTotalsNode>>,
    right: Option<Arc<PolicyTotalsNode>>,
}

#[cfg(test)]
fn balanced_topology_height(leaves: u64) -> u16 {
    if leaves == 0 {
        0
    } else {
        let height = u64::BITS - (leaves - 1).leading_zeros() + 1;
        u16::try_from(height).unwrap_or(u16::MAX)
    }
}

impl PolicyTotals {
    fn build(policies: &[CanonicalPolicy]) -> Result<Self, TableDataError> {
        let count = u64::try_from(policies.len())
            .map_err(|_| invalid("column policy count exceeds the u64 index domain"))?;
        let root = build_policy_totals(policies, 0)?;
        let aggregate = root
            .as_ref()
            .map_or(PolicyAggregate::default(), |root| root.aggregate);
        Ok(Self {
            root,
            count,
            aggregate,
        })
    }

    fn update(&self, slot: u64, policy: CanonicalPolicy) -> Result<Self, TableDataError> {
        if slot >= self.count {
            return Err(invalid("policy total update references an unknown slot"));
        }
        let root = update_policy_totals(
            self.root
                .as_ref()
                .ok_or_else(|| invalid("policy total tree is empty"))?,
            slot,
            policy,
        )?;
        Ok(Self {
            aggregate: root.aggregate,
            root: Some(root),
            count: self.count,
        })
    }

    fn fixed_and_min_total(&self) -> f64 {
        self.aggregate
            .fixed_sum
            .checked_add(self.aggregate.flex_floor_sum)
            .and_then(ExactScalar::to_f64)
            .expect("canonical column totals fit the exact scalar domain")
    }

    fn flex_weight_sum(&self) -> f64 {
        self.aggregate
            .flex_weight_sum
            .to_f64()
            .expect("canonical flex weights fit the exact scalar domain")
    }

    #[cfg(test)]
    fn height(&self) -> u16 {
        balanced_topology_height(self.count)
    }

    #[cfg(test)]
    fn storage_nodes(&self) -> usize {
        policy_totals_storage_nodes(self.root.as_ref())
    }
}

#[cfg(test)]
fn policy_totals_storage_nodes(node: Option<&Arc<PolicyTotalsNode>>) -> usize {
    node.map_or(0, |node| {
        1_usize
            .saturating_add(policy_totals_storage_nodes(node.left.as_ref()))
            .saturating_add(policy_totals_storage_nodes(node.right.as_ref()))
    })
}

fn build_policy_totals(
    policies: &[CanonicalPolicy],
    start: u64,
) -> Result<Option<Arc<PolicyTotalsNode>>, TableDataError> {
    if policies.is_empty() {
        return Ok(None);
    }
    let length = u64::try_from(policies.len())
        .map_err(|_| invalid("policy total tree length exceeds u64"))?;
    let end = start
        .checked_add(length)
        .ok_or_else(|| invalid("policy total tree range exhausted"))?;
    if policies.len() == 1 {
        return Ok(Some(Arc::new(PolicyTotalsNode {
            start,
            end,
            aggregate: PolicyAggregate::from_policy(policies[0])?,
            left: None,
            right: None,
        })));
    }
    let middle = policies.len() / 2;
    let left = build_policy_totals(&policies[..middle], start)?;
    let right_start = start
        .checked_add(u64::try_from(middle).map_err(|_| invalid("policy split exceeds u64"))?)
        .ok_or_else(|| invalid("policy split exhausted"))?;
    let right = build_policy_totals(&policies[middle..], right_start)?;
    let aggregate = PolicyAggregate::combine(
        left.as_ref().expect("nonempty left").aggregate,
        right.as_ref().expect("nonempty right").aggregate,
    )?;
    Ok(Some(Arc::new(PolicyTotalsNode {
        start,
        end,
        aggregate,
        left,
        right,
    })))
}

fn update_policy_totals(
    node: &Arc<PolicyTotalsNode>,
    slot: u64,
    policy: CanonicalPolicy,
) -> Result<Arc<PolicyTotalsNode>, TableDataError> {
    if slot < node.start || slot >= node.end {
        return Err(invalid("policy total update is out of bounds"));
    }
    if node.end - node.start == 1 {
        return Ok(Arc::new(PolicyTotalsNode {
            aggregate: PolicyAggregate::from_policy(policy)?,
            ..node.as_ref().clone()
        }));
    }
    let mut left = node.left.clone();
    let mut right = node.right.clone();
    let left_end = left.as_ref().expect("branch left").end;
    if slot < left_end {
        left = Some(update_policy_totals(
            left.as_ref().expect("branch left"),
            slot,
            policy,
        )?);
    } else {
        right = Some(update_policy_totals(
            right.as_ref().expect("branch right"),
            slot,
            policy,
        )?);
    }
    let aggregate = PolicyAggregate::combine(
        left.as_ref().expect("branch left").aggregate,
        right.as_ref().expect("branch right").aggregate,
    )?;
    Ok(Arc::new(PolicyTotalsNode {
        start: node.start,
        end: node.end,
        aggregate,
        left,
        right,
    }))
}

// Every layout scalar is an f32 promoted to f64. Six limbs in units of the
// smallest f32 quantum cover the complete f32 domain plus u64 multiplicity.
// Aggregates remain exact until the final solve/range conversion to f64.
const EXACT_SCALAR_BASE_EXPONENT: i32 = -149;
const EXACT_SCALAR_LIMBS: usize = 6;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ExactScalar([u64; EXACT_SCALAR_LIMBS]);

impl ExactScalar {
    pub(crate) fn from_canonical(value: f64) -> Result<Self, &'static str> {
        if !value.is_finite() || !(COLUMN_EXTENT_EPSILON..=COLUMN_EXTENT_MAX).contains(&value) {
            return Err("exact scalar is outside the canonical domain");
        }
        let narrowed = value as f32;
        if f64::from(narrowed).to_bits() != value.to_bits() {
            return Err("exact scalar was not canonicalized through f32");
        }
        let bits = narrowed.to_bits();
        let encoded_exponent = i32::try_from((bits >> 23) & 0xff)
            .map_err(|_| "exact scalar exponent is not representable")?;
        if encoded_exponent == 0 {
            return Err("canonical exact scalar must be a normal f32 value");
        }
        let mantissa = u64::from((1_u32 << 23) | (bits & ((1_u32 << 23) - 1)));
        let least_bit_exponent = encoded_exponent - 127 - 23;
        let shift = usize::try_from(least_bit_exponent - EXACT_SCALAR_BASE_EXPONENT)
            .map_err(|_| "exact scalar is below the accumulator domain")?;
        let limb = shift / u64::BITS as usize;
        let offset = shift % u64::BITS as usize;
        if limb >= EXACT_SCALAR_LIMBS {
            return Err("exact scalar exceeds the accumulator domain");
        }
        let mut limbs = [0; EXACT_SCALAR_LIMBS];
        limbs[limb] = mantissa << offset;
        if offset != 0 && limb + 1 < EXACT_SCALAR_LIMBS {
            limbs[limb + 1] = mantissa >> (u64::BITS as usize - offset);
        } else if offset != 0 && mantissa >> (u64::BITS as usize - offset) != 0 {
            return Err("exact scalar exceeds the accumulator domain");
        }
        Ok(Self(limbs))
    }

    pub(crate) fn checked_add(self, other: Self) -> Result<Self, &'static str> {
        let mut limbs = [0; EXACT_SCALAR_LIMBS];
        let mut carry = false;
        for (index, result) in limbs.iter_mut().enumerate() {
            let (partial, first_carry) = self.0[index].overflowing_add(other.0[index]);
            let (sum, second_carry) = partial.overflowing_add(u64::from(carry));
            *result = sum;
            carry = first_carry || second_carry;
        }
        if carry {
            return Err("exact scalar sum exhausted the accumulator");
        }
        Ok(Self(limbs))
    }

    pub(crate) fn checked_sub(self, other: Self) -> Result<Self, &'static str> {
        let mut limbs = [0; EXACT_SCALAR_LIMBS];
        let mut borrow = false;
        for (index, result) in limbs.iter_mut().enumerate() {
            let (partial, first_borrow) = self.0[index].overflowing_sub(other.0[index]);
            let (difference, second_borrow) = partial.overflowing_sub(u64::from(borrow));
            *result = difference;
            borrow = first_borrow || second_borrow;
        }
        if borrow {
            return Err("exact scalar subtraction underflowed");
        }
        Ok(Self(limbs))
    }

    pub(crate) fn checked_mul_u64(self, multiplier: u64) -> Result<Self, &'static str> {
        if multiplier == 0 || self == Self::default() {
            return Ok(Self::default());
        }
        let mut limbs = [0; EXACT_SCALAR_LIMBS];
        let mut carry = 0_u128;
        for (index, limb) in self.0.iter().copied().enumerate() {
            let product = u128::from(limb) * u128::from(multiplier) + carry;
            limbs[index] = product as u64;
            carry = product >> 64;
        }
        if carry != 0 {
            return Err("exact scalar product exhausted the accumulator");
        }
        Ok(Self(limbs))
    }

    pub(crate) fn to_f64(self) -> Result<f64, &'static str> {
        let Some(mut highest) = self.highest_bit() else {
            return Ok(0.0);
        };
        let shift = highest.saturating_sub(f64::MANTISSA_DIGITS as usize - 1);
        let mut significand = self.shifted_u64(shift) & ((1_u64 << 53) - 1);
        if shift != 0 {
            let halfway = self.bit(shift - 1);
            let below_halfway = shift > 1 && self.any_bits_below(shift - 1);
            if halfway && (below_halfway || significand & 1 != 0) {
                significand = significand
                    .checked_add(1)
                    .ok_or("exact scalar rounding overflowed")?;
                if significand == 1_u64 << 53 {
                    significand >>= 1;
                    highest = highest
                        .checked_add(1)
                        .ok_or("exact scalar exponent overflowed")?;
                }
            }
        }

        let exponent = i32::try_from(highest).map_err(|_| "exact scalar exponent exceeds i32")?
            + EXACT_SCALAR_BASE_EXPONENT;
        if !(-1022..=1023).contains(&exponent) {
            return Err("exact scalar is not representable as a normal f64");
        }
        let normalized = if highest < 52 {
            significand << (52 - highest)
        } else {
            significand
        };
        let biased = u64::try_from(exponent + 1023)
            .map_err(|_| "exact scalar exponent is not representable")?;
        let fraction = normalized - (1_u64 << 52);
        Ok(f64::from_bits((biased << 52) | fraction))
    }

    pub(crate) fn to_f64_pair(self) -> Result<(f64, f64), &'static str> {
        let high = self.to_f64()?;
        if high == 0.0 {
            return Ok((0.0, 0.0));
        }
        let represented = Self::from_representable_f64(high)?;
        let low = match self.numeric_cmp(represented) {
            core::cmp::Ordering::Less => -represented.checked_sub(self)?.to_f64()?,
            core::cmp::Ordering::Equal => 0.0,
            core::cmp::Ordering::Greater => self.checked_sub(represented)?.to_f64()?,
        };
        Ok((high, low))
    }

    fn highest_bit(self) -> Option<usize> {
        self.0
            .iter()
            .enumerate()
            .rev()
            .find(|(_, limb)| **limb != 0)
            .map(|(index, limb)| {
                index * u64::BITS as usize + (u64::BITS - 1 - limb.leading_zeros()) as usize
            })
    }

    fn shifted_u64(self, shift: usize) -> u64 {
        let limb = shift / u64::BITS as usize;
        let offset = shift % u64::BITS as usize;
        let Some(&low) = self.0.get(limb) else {
            return 0;
        };
        if offset == 0 {
            low
        } else {
            let high = self.0.get(limb + 1).copied().unwrap_or(0);
            (low >> offset) | (high << (u64::BITS as usize - offset))
        }
    }

    fn bit(self, bit: usize) -> bool {
        self.0
            .get(bit / u64::BITS as usize)
            .is_some_and(|limb| limb & (1_u64 << (bit % u64::BITS as usize)) != 0)
    }

    fn any_bits_below(self, exclusive: usize) -> bool {
        let whole_limbs = exclusive / u64::BITS as usize;
        if self.0[..whole_limbs.min(self.0.len())]
            .iter()
            .any(|limb| *limb != 0)
        {
            return true;
        }
        let remainder = exclusive % u64::BITS as usize;
        remainder != 0
            && self
                .0
                .get(whole_limbs)
                .is_some_and(|limb| limb & ((1_u64 << remainder) - 1) != 0)
    }

    fn numeric_cmp(self, other: Self) -> core::cmp::Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }

    fn from_representable_f64(value: f64) -> Result<Self, &'static str> {
        if !value.is_finite() || value <= 0.0 {
            return Err("represented exact scalar must be finite and positive");
        }
        let bits = value.to_bits();
        let encoded_exponent = i32::try_from((bits >> 52) & 0x7ff)
            .map_err(|_| "represented exact scalar exponent is invalid")?;
        if encoded_exponent == 0 {
            return Err("represented exact scalar may not be subnormal");
        }
        let mut significand = (1_u64 << 52) | (bits & ((1_u64 << 52) - 1));
        let shift = encoded_exponent - 1023 - 52 - EXACT_SCALAR_BASE_EXPONENT;
        if shift < 0 {
            let right = u32::try_from(-shift)
                .map_err(|_| "represented exact scalar right shift is invalid")?;
            if right >= u64::BITS || significand & ((1_u64 << right) - 1) != 0 {
                return Err("represented f64 is outside the exact scalar quantum");
            }
            significand >>= right;
            return Ok(Self::from_low_u64(significand));
        }
        let shift =
            usize::try_from(shift).map_err(|_| "represented exact scalar left shift is invalid")?;
        let limb = shift / u64::BITS as usize;
        let offset = shift % u64::BITS as usize;
        if limb >= EXACT_SCALAR_LIMBS {
            return Err("represented exact scalar exceeds the accumulator");
        }
        let mut limbs = [0; EXACT_SCALAR_LIMBS];
        limbs[limb] = significand << offset;
        if offset != 0 {
            let Some(next) = limbs.get_mut(limb + 1) else {
                return Err("represented exact scalar exceeds the accumulator");
            };
            *next = significand >> (u64::BITS as usize - offset);
        }
        Ok(Self(limbs))
    }

    const fn from_low_u64(value: u64) -> Self {
        let mut limbs = [0; EXACT_SCALAR_LIMBS];
        limbs[0] = value;
        Self(limbs)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct EventDelta {
    lower_weight: ExactScalar,
    upper_weight: ExactScalar,
    lower_floor: ExactScalar,
    upper_count: i128,
}

impl EventDelta {
    fn combine(left: Self, right: Self) -> Result<Self, TableDataError> {
        Ok(Self {
            lower_weight: left
                .lower_weight
                .checked_add(right.lower_weight)
                .map_err(invalid)?,
            upper_weight: left
                .upper_weight
                .checked_add(right.upper_weight)
                .map_err(invalid)?,
            lower_floor: left
                .lower_floor
                .checked_add(right.lower_floor)
                .map_err(invalid)?,
            upper_count: left
                .upper_count
                .checked_add(right.upper_count)
                .ok_or_else(|| invalid("column upper-event count exhausted"))?,
        })
    }

    fn combine_axis(self, other: Self) -> Result<Self, AxisGeometryError> {
        Ok(Self {
            lower_weight: self
                .lower_weight
                .checked_add(other.lower_weight)
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
            upper_weight: self
                .upper_weight
                .checked_add(other.upper_weight)
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
            lower_floor: self
                .lower_floor
                .checked_add(other.lower_floor)
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
            upper_count: self
                .upper_count
                .checked_add(other.upper_count)
                .ok_or(AxisGeometryError::IndexOverflow)?,
        })
    }
}

fn exact_capacity(count: u64) -> Result<ExactScalar, &'static str> {
    ExactScalar::from_canonical(COLUMN_EXTENT_MAX)?.checked_mul_u64(count)
}

fn flex_linear_terms_raw(
    floor: ExactScalar,
    flex_count: u64,
    delta: EventDelta,
) -> Result<(f64, f64), &'static str> {
    let upper_count = u64::try_from(delta.upper_count)
        .map_err(|_| "upper-event count is negative or exceeds u64")?;
    if upper_count > flex_count {
        return Err("upper-event count exceeds the flex-column count");
    }
    let inactive_floor = floor.checked_sub(delta.lower_floor)?;
    let active_weight = delta.lower_weight.checked_sub(delta.upper_weight)?;
    let saturated = exact_capacity(upper_count)?;
    let base = inactive_floor.checked_add(saturated)?.to_f64()?;
    Ok((base, active_weight.to_f64()?))
}

fn flex_linear_terms(
    floor: ExactScalar,
    flex_count: u64,
    delta: EventDelta,
) -> Result<(f64, f64), TableDataError> {
    flex_linear_terms_raw(floor, flex_count, delta).map_err(invalid)
}

fn flex_extent(
    floor: ExactScalar,
    flex_count: u64,
    lambda: f64,
    delta: EventDelta,
) -> Result<f64, TableDataError> {
    let (base, slope) = flex_linear_terms(floor, flex_count, delta)?;
    checked_sum([base, checked_product(lambda, slope)?])
}

fn flex_extent_for_range(
    base: OrderRangeAggregate,
    lambda: f64,
    delta: EventDelta,
) -> Result<f64, AxisGeometryError> {
    if u64::try_from(delta.upper_count).ok() == Some(base.flex_count) {
        return base
            .fixed_sum
            .checked_add(
                exact_capacity(base.flex_count)
                    .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
            )
            .and_then(ExactScalar::to_f64)
            .map_err(|_| AxisGeometryError::UnrepresentableDistance);
    }
    let (intercept, slope) = flex_linear_terms_raw(base.floor_sum, base.flex_count, delta)
        .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
    let extent = intercept + lambda * slope;
    extent
        .is_finite()
        .then_some(extent)
        .ok_or(AxisGeometryError::UnrepresentableDistance)
}

#[derive(Clone)]
struct EventTree {
    keys: Arc<[u64]>,
    coordinates: Arc<BTreeMap<u64, usize>>,
    contribution_positions: Arc<BTreeMap<EventContributionKey, (usize, usize)>>,
    #[cfg(test)]
    max_identity_height: u16,
    root: Option<Arc<EventNode>>,
}

#[derive(Clone)]
struct EventNode {
    start: usize,
    end: usize,
    delta: EventDelta,
    max_key: u64,
    identity_root: Option<Arc<EventIdentityNode>>,
    left: Option<Arc<EventNode>>,
    right: Option<Arc<EventNode>>,
}

impl EventTree {
    fn build(
        policies: &[CanonicalPolicy],
        catalog: &BTreeSet<FlexIdentity>,
    ) -> Result<Self, TableDataError> {
        let mut contributions_by_key = BTreeMap::<u64, Vec<EventContributionKey>>::new();
        for identity in catalog.iter().copied() {
            for kind in [EventKind::Lower, EventKind::Upper] {
                let contribution = EventContributionKey { identity, kind };
                contributions_by_key
                    .entry(contribution.event_key())
                    .or_default()
                    .push(contribution);
            }
        }
        for contributions in contributions_by_key.values_mut() {
            contributions.sort_unstable();
        }
        let keys: Arc<[u64]> = contributions_by_key
            .keys()
            .copied()
            .collect::<Vec<_>>()
            .into();
        let coordinates: BTreeMap<_, _> = keys
            .iter()
            .copied()
            .enumerate()
            .map(|(index, key)| (key, index))
            .collect();
        let mut policy_counts = BTreeMap::<FlexIdentity, u64>::new();
        for policy in policies.iter().copied() {
            if let Some(identity) = policy.flex_identity() {
                let count = policy_counts.entry(identity).or_default();
                *count = count
                    .checked_add(1)
                    .ok_or_else(|| invalid("flex policy multiplicity exhausted"))?;
            }
        }
        let mut contribution_positions = BTreeMap::new();
        let mut identity_roots = Vec::with_capacity(keys.len());
        #[cfg(test)]
        let mut max_identity_height = 0;
        for (coordinate, key) in keys.iter().copied().enumerate() {
            let contributions = contributions_by_key
                .get(&key)
                .ok_or_else(|| invalid("event coordinate has no schema contribution"))?;
            let leaves: Vec<_> = contributions
                .iter()
                .copied()
                .enumerate()
                .map(|(position, contribution)| {
                    contribution_positions.insert(contribution, (coordinate, position));
                    (
                        contribution,
                        policy_counts
                            .get(&contribution.identity)
                            .copied()
                            .unwrap_or(0),
                    )
                })
                .collect();
            #[cfg(test)]
            {
                max_identity_height = max_identity_height.max(balanced_topology_height(
                    u64::try_from(leaves.len())
                        .map_err(|_| invalid("event identity count exceeds u64"))?,
                ));
            }
            identity_roots.push(build_event_identity_tree(&leaves, 0)?);
        }
        Ok(Self {
            root: build_event_tree(&keys, &identity_roots, 0, keys.len())?,
            keys,
            coordinates: Arc::new(coordinates),
            contribution_positions: Arc::new(contribution_positions),
            #[cfg(test)]
            max_identity_height,
        })
    }

    fn replace(&self, old: CanonicalPolicy, new: CanonicalPolicy) -> Result<Self, TableDataError> {
        let mut root = self.root.clone();
        for (policy, direction) in [(old, -1_i8), (new, 1_i8)] {
            if policy.is_flex() {
                for contribution in EventContributionKey::for_policy(policy)? {
                    let (coordinate, identity_position) = *self
                        .contribution_positions
                        .get(&contribution)
                        .ok_or_else(|| {
                            invalid("flex contribution is absent from schema catalog")
                        })?;
                    root = Some(update_event_tree(
                        root.as_ref()
                            .ok_or_else(|| invalid("event tree is empty"))?,
                        coordinate,
                        identity_position,
                        direction,
                    )?);
                }
            }
        }
        Ok(Self {
            keys: Arc::clone(&self.keys),
            coordinates: Arc::clone(&self.coordinates),
            contribution_positions: Arc::clone(&self.contribution_positions),
            #[cfg(test)]
            max_identity_height: self.max_identity_height,
            root,
        })
    }

    fn points_for(&self, policy: CanonicalPolicy) -> Result<[Arc<WavePoint>; 2], TableDataError> {
        if !policy.is_flex() {
            return Err(invalid("fixed policy has no flex events"));
        }
        let [lower_contribution, upper_contribution] = EventContributionKey::for_policy(policy)?;
        let lower = u64::try_from(
            *self
                .coordinates
                .get(&lower_contribution.event_key())
                .ok_or_else(|| invalid("lower flex event is absent from schema catalog"))?,
        )
        .map_err(|_| invalid("lower flex coordinate exceeds u64"))?;
        let upper = u64::try_from(
            *self
                .coordinates
                .get(&upper_contribution.event_key())
                .ok_or_else(|| invalid("upper flex event is absent from schema catalog"))?,
        )
        .map_err(|_| invalid("upper flex coordinate exceeds u64"))?;
        Ok([
            Arc::new(WavePoint {
                coordinate: lower,
                delta: lower_contribution.unit_delta()?,
            }),
            Arc::new(WavePoint {
                coordinate: upper,
                delta: upper_contribution.unit_delta()?,
            }),
        ])
    }

    fn solve_lambda(
        &self,
        floor: ExactScalar,
        flex_count: u64,
        target: f64,
    ) -> Result<(f64, usize), TableDataError> {
        let root = self
            .root
            .as_ref()
            .ok_or_else(|| invalid("flex event tree is empty"))?;
        let mut state = EventPrefix::default();
        let _boundary_found = consume_events(root, floor, flex_count, target, &mut state)?;
        let (base, slope) = flex_linear_terms(floor, flex_count, state.delta)?;
        if slope <= 0.0 {
            return Err(invalid(format!(
                "flex event slope cannot resolve requested width (floor={}, target={target}, lower_weight={:?}, upper_weight={:?}, upper_count={}, work={})",
                floor.to_f64().unwrap_or(f64::INFINITY),
                state.delta.lower_weight,
                state.delta.upper_weight,
                state.delta.upper_count,
                state.work
            )));
        }
        let numerator = checked_sum([target, -base])?;
        let lambda = numerator / slope;
        if !lambda.is_finite() || lambda < 0.0 {
            return Err(invalid("resolved flex lambda is not representable"));
        }
        Ok((lambda, state.work))
    }

    fn evaluate(
        &self,
        floor: ExactScalar,
        flex_count: u64,
        lambda: f64,
    ) -> Result<f64, TableDataError> {
        if self.root.is_none() || lambda == 0.0 {
            return floor.to_f64().map_err(invalid);
        }
        let key = lambda.to_bits();
        let mut work = 0;
        let prefix = event_prefix(self.root.as_ref(), key, &mut work)?;
        flex_extent(floor, flex_count, lambda, prefix)
    }

    #[cfg(test)]
    fn height(&self) -> u16 {
        balanced_topology_height(u64::try_from(self.keys.len()).unwrap_or(u64::MAX))
    }

    #[cfg(test)]
    fn max_identity_height(&self) -> u16 {
        self.max_identity_height
    }

    #[cfg(test)]
    fn storage_nodes(&self) -> usize {
        event_storage_nodes(self.root.as_ref())
    }
}

#[cfg(test)]
fn event_identity_storage_nodes(node: Option<&Arc<EventIdentityNode>>) -> usize {
    node.map_or(0, |node| {
        1_usize
            .saturating_add(event_identity_storage_nodes(node.left.as_ref()))
            .saturating_add(event_identity_storage_nodes(node.right.as_ref()))
    })
}

#[cfg(test)]
fn event_storage_nodes(node: Option<&Arc<EventNode>>) -> usize {
    node.map_or(0, |node| {
        1_usize
            .saturating_add(event_identity_storage_nodes(node.identity_root.as_ref()))
            .saturating_add(event_storage_nodes(node.left.as_ref()))
            .saturating_add(event_storage_nodes(node.right.as_ref()))
    })
}

#[derive(Clone)]
struct EventIdentityNode {
    start: usize,
    end: usize,
    delta: EventDelta,
    unit: EventDelta,
    multiplicity: u64,
    left: Option<Arc<EventIdentityNode>>,
    right: Option<Arc<EventIdentityNode>>,
}

fn scaled_event_delta(unit: EventDelta, multiplicity: u64) -> Result<EventDelta, TableDataError> {
    Ok(EventDelta {
        lower_weight: unit
            .lower_weight
            .checked_mul_u64(multiplicity)
            .map_err(invalid)?,
        lower_floor: unit
            .lower_floor
            .checked_mul_u64(multiplicity)
            .map_err(invalid)?,
        upper_weight: unit
            .upper_weight
            .checked_mul_u64(multiplicity)
            .map_err(invalid)?,
        upper_count: unit
            .upper_count
            .checked_mul(i128::from(multiplicity))
            .ok_or_else(|| invalid("upper-event multiplicity exhausted"))?,
    })
}

fn build_event_identity_tree(
    leaves: &[(EventContributionKey, u64)],
    start: usize,
) -> Result<Arc<EventIdentityNode>, TableDataError> {
    if leaves.is_empty() {
        return Err(invalid("event coordinate has no identity leaves"));
    }
    let end = start
        .checked_add(leaves.len())
        .ok_or_else(|| invalid("event identity range exhausted"))?;
    if leaves.len() == 1 {
        let unit = leaves[0].0.unit_delta()?;
        return Ok(Arc::new(EventIdentityNode {
            start,
            end,
            delta: scaled_event_delta(unit, leaves[0].1)?,
            unit,
            multiplicity: leaves[0].1,
            left: None,
            right: None,
        }));
    }
    let middle = leaves.len() / 2;
    let left = build_event_identity_tree(&leaves[..middle], start)?;
    let right = build_event_identity_tree(&leaves[middle..], start + middle)?;
    Ok(Arc::new(EventIdentityNode {
        start,
        end,
        delta: EventDelta::combine(left.delta, right.delta)?,
        unit: EventDelta::default(),
        multiplicity: 0,
        left: Some(left),
        right: Some(right),
    }))
}

fn update_event_identity_tree(
    node: &Arc<EventIdentityNode>,
    position: usize,
    direction: i8,
) -> Result<Arc<EventIdentityNode>, TableDataError> {
    if position < node.start || position >= node.end {
        return Err(invalid("event identity update is out of bounds"));
    }
    if node.end - node.start == 1 {
        let multiplicity = match direction {
            1 => node
                .multiplicity
                .checked_add(1)
                .ok_or_else(|| invalid("event identity multiplicity exhausted"))?,
            -1 => node
                .multiplicity
                .checked_sub(1)
                .ok_or_else(|| invalid("event identity multiplicity underflow"))?,
            _ => return Err(invalid("event identity update direction must be -1 or 1")),
        };
        return Ok(Arc::new(EventIdentityNode {
            delta: scaled_event_delta(node.unit, multiplicity)?,
            multiplicity,
            ..node.as_ref().clone()
        }));
    }
    let mut left = node.left.clone();
    let mut right = node.right.clone();
    if position < left.as_ref().expect("event identity left").end {
        left = Some(update_event_identity_tree(
            left.as_ref().expect("event identity left"),
            position,
            direction,
        )?);
    } else {
        right = Some(update_event_identity_tree(
            right.as_ref().expect("event identity right"),
            position,
            direction,
        )?);
    }
    let delta = EventDelta::combine(
        left.as_ref().expect("event identity left").delta,
        right.as_ref().expect("event identity right").delta,
    )?;
    Ok(Arc::new(EventIdentityNode {
        delta,
        left,
        right,
        ..node.as_ref().clone()
    }))
}

fn build_event_tree(
    keys: &[u64],
    identity_roots: &[Arc<EventIdentityNode>],
    start: usize,
    end: usize,
) -> Result<Option<Arc<EventNode>>, TableDataError> {
    if start == end {
        return Ok(None);
    }
    if end - start == 1 {
        return Ok(Some(Arc::new(EventNode {
            start,
            end,
            delta: identity_roots[start].delta,
            max_key: keys[start],
            identity_root: Some(Arc::clone(&identity_roots[start])),
            left: None,
            right: None,
        })));
    }
    let middle = start + (end - start) / 2;
    let left = build_event_tree(keys, identity_roots, start, middle)?;
    let right = build_event_tree(keys, identity_roots, middle, end)?;
    let delta = EventDelta::combine(
        left.as_ref().expect("event left").delta,
        right.as_ref().expect("event right").delta,
    )?;
    Ok(Some(Arc::new(EventNode {
        start,
        end,
        delta,
        max_key: keys[end - 1],
        identity_root: None,
        left,
        right,
    })))
}

fn update_event_tree(
    node: &Arc<EventNode>,
    coordinate: usize,
    identity_position: usize,
    direction: i8,
) -> Result<Arc<EventNode>, TableDataError> {
    if coordinate < node.start || coordinate >= node.end {
        return Err(invalid("event update coordinate is out of bounds"));
    }
    if node.end - node.start == 1 {
        let identity_root = update_event_identity_tree(
            node.identity_root
                .as_ref()
                .ok_or_else(|| invalid("event leaf has no identity topology"))?,
            identity_position,
            direction,
        )?;
        return Ok(Arc::new(EventNode {
            delta: identity_root.delta,
            identity_root: Some(identity_root),
            ..node.as_ref().clone()
        }));
    }
    let mut left = node.left.clone();
    let mut right = node.right.clone();
    if coordinate < left.as_ref().expect("event left").end {
        left = Some(update_event_tree(
            left.as_ref().expect("event left"),
            coordinate,
            identity_position,
            direction,
        )?);
    } else {
        right = Some(update_event_tree(
            right.as_ref().expect("event right"),
            coordinate,
            identity_position,
            direction,
        )?);
    }
    let combined = EventDelta::combine(
        left.as_ref().expect("event left").delta,
        right.as_ref().expect("event right").delta,
    )?;
    Ok(Arc::new(EventNode {
        delta: combined,
        left,
        right,
        ..node.as_ref().clone()
    }))
}

#[derive(Default)]
struct EventPrefix {
    delta: EventDelta,
    work: usize,
}

fn consume_events(
    node: &EventNode,
    floor: ExactScalar,
    flex_count: u64,
    target: f64,
    state: &mut EventPrefix,
) -> Result<bool, TableDataError> {
    state.work = state.work.saturating_add(1);
    let candidate_delta = EventDelta::combine(state.delta, node.delta)?;
    let lambda = f64::from_bits(node.max_key);
    let candidate = flex_extent(floor, flex_count, lambda, candidate_delta)?;
    if candidate <= target {
        state.delta = candidate_delta;
        return Ok(false);
    }
    if node.end - node.start == 1 {
        return Ok(true);
    }
    if consume_events(
        node.left.as_ref().expect("event left"),
        floor,
        flex_count,
        target,
        state,
    )? {
        return Ok(true);
    }
    consume_events(
        node.right.as_ref().expect("event right"),
        floor,
        flex_count,
        target,
        state,
    )
}

fn event_prefix(
    node: Option<&Arc<EventNode>>,
    key: u64,
    work: &mut usize,
) -> Result<EventDelta, TableDataError> {
    let Some(node) = node else {
        return Ok(EventDelta::default());
    };
    *work = work.saturating_add(1);
    if node.max_key <= key {
        return Ok(node.delta);
    }
    if node.end - node.start == 1 {
        return Ok(EventDelta::default());
    }
    let left = node.left.as_ref().expect("event left");
    if key <= left.max_key {
        event_prefix(Some(left), key, work)
    } else {
        EventDelta::combine(left.delta, event_prefix(node.right.as_ref(), key, work)?)
    }
}

fn checked_product(left: f64, right: f64) -> Result<f64, TableDataError> {
    let product = left * right;
    product
        .is_finite()
        .then_some(product)
        .ok_or_else(|| invalid("column geometry product is not representable"))
}

const WAVELET_RADIX_BITS: u32 = 4;
const WAVELET_RADIX: usize = 1 << WAVELET_RADIX_BITS;
const DIGIT_LEAF_CAPACITY: usize = 64;

#[derive(Clone, Debug)]
struct WavePoint {
    coordinate: u64,
    delta: EventDelta,
}

#[derive(Clone, Debug)]
struct WaveletEntry {
    digit: u8,
    point: Arc<WavePoint>,
}

#[derive(Clone, Copy, Debug)]
struct DigitAggregate {
    counts: [u64; WAVELET_RADIX],
    lower_weights: [ExactScalar; WAVELET_RADIX],
    lower_floors: [ExactScalar; WAVELET_RADIX],
    upper_weights: [ExactScalar; WAVELET_RADIX],
    upper_counts: [i128; WAVELET_RADIX],
}

impl Default for DigitAggregate {
    fn default() -> Self {
        Self {
            counts: [0; WAVELET_RADIX],
            lower_weights: [ExactScalar::default(); WAVELET_RADIX],
            lower_floors: [ExactScalar::default(); WAVELET_RADIX],
            upper_weights: [ExactScalar::default(); WAVELET_RADIX],
            upper_counts: [0; WAVELET_RADIX],
        }
    }
}

impl DigitAggregate {
    fn delta(self, digit: usize) -> EventDelta {
        EventDelta {
            lower_weight: self.lower_weights[digit],
            lower_floor: self.lower_floors[digit],
            upper_weight: self.upper_weights[digit],
            upper_count: self.upper_counts[digit],
        }
    }

    fn from_entries(entries: &[WaveletEntry]) -> Result<Self, TableDataError> {
        let mut aggregate = Self::default();
        for entry in entries {
            let digit = usize::from(entry.digit);
            aggregate.counts[digit] = aggregate.counts[digit]
                .checked_add(1)
                .ok_or_else(|| invalid("wavelet digit count exhausted"))?;
            aggregate.lower_weights[digit] = aggregate.lower_weights[digit]
                .checked_add(entry.point.delta.lower_weight)
                .map_err(invalid)?;
            aggregate.lower_floors[digit] = aggregate.lower_floors[digit]
                .checked_add(entry.point.delta.lower_floor)
                .map_err(invalid)?;
            aggregate.upper_weights[digit] = aggregate.upper_weights[digit]
                .checked_add(entry.point.delta.upper_weight)
                .map_err(invalid)?;
            aggregate.upper_counts[digit] = aggregate.upper_counts[digit]
                .checked_add(entry.point.delta.upper_count)
                .ok_or_else(|| invalid("wavelet upper-event count exhausted"))?;
        }
        Ok(aggregate)
    }

    fn combine(left: Self, right: Self) -> Result<Self, TableDataError> {
        let mut combined = Self::default();
        for digit in 0..WAVELET_RADIX {
            combined.counts[digit] = left.counts[digit]
                .checked_add(right.counts[digit])
                .ok_or_else(|| invalid("wavelet digit count exhausted"))?;
            combined.lower_weights[digit] = left.lower_weights[digit]
                .checked_add(right.lower_weights[digit])
                .map_err(invalid)?;
            combined.lower_floors[digit] = left.lower_floors[digit]
                .checked_add(right.lower_floors[digit])
                .map_err(invalid)?;
            combined.upper_weights[digit] = left.upper_weights[digit]
                .checked_add(right.upper_weights[digit])
                .map_err(invalid)?;
            combined.upper_counts[digit] = left.upper_counts[digit]
                .checked_add(right.upper_counts[digit])
                .ok_or_else(|| invalid("wavelet upper-event count exhausted"))?;
        }
        Ok(combined)
    }

    fn add_assign_checked(&mut self, other: Self) -> Result<(), AxisGeometryError> {
        for digit in 0..WAVELET_RADIX {
            self.counts[digit] = self.counts[digit]
                .checked_add(other.counts[digit])
                .ok_or(AxisGeometryError::IndexOverflow)?;
            self.lower_weights[digit] = self.lower_weights[digit]
                .checked_add(other.lower_weights[digit])
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
            self.lower_floors[digit] = self.lower_floors[digit]
                .checked_add(other.lower_floors[digit])
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
            self.upper_weights[digit] = self.upper_weights[digit]
                .checked_add(other.upper_weights[digit])
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
            self.upper_counts[digit] = self.upper_counts[digit]
                .checked_add(other.upper_counts[digit])
                .ok_or(AxisGeometryError::IndexOverflow)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct DigitRope {
    root: Option<Arc<DigitNode>>,
}

#[derive(Clone)]
enum DigitNode {
    Leaf {
        entries: Arc<[WaveletEntry]>,
        aggregate: DigitAggregate,
    },
    Branch {
        left: Arc<DigitNode>,
        right: Arc<DigitNode>,
        height: u16,
        len: u64,
        aggregate: DigitAggregate,
    },
}

impl DigitRope {
    fn build(entries: &[WaveletEntry]) -> Result<Self, TableDataError> {
        if entries.is_empty() {
            return Ok(Self { root: None });
        }
        let mut leaves = Vec::with_capacity(entries.len().div_ceil(DIGIT_LEAF_CAPACITY));
        for chunk in entries.chunks(DIGIT_LEAF_CAPACITY) {
            leaves.push(make_digit_leaf(chunk.to_vec())?);
        }
        Ok(Self {
            root: Some(build_digit_balanced(&leaves)?),
        })
    }

    fn len(&self) -> u64 {
        self.root.as_ref().map_or(0, digit_len)
    }

    fn total(&self) -> DigitAggregate {
        self.root
            .as_ref()
            .map_or(DigitAggregate::default(), digit_aggregate)
    }

    fn insert(&self, index: u64, entry: WaveletEntry) -> Result<Self, TableDataError> {
        if index > self.len() {
            return Err(invalid("wavelet insertion index is out of bounds"));
        }
        let root = match self.root.as_ref() {
            Some(root) => insert_digit_node(root, index, entry)?,
            None => make_digit_leaf(vec![entry])?,
        };
        Ok(Self { root: Some(root) })
    }

    fn remove(&self, index: u64) -> Result<(Self, WaveletEntry), TableDataError> {
        if index >= self.len() {
            return Err(invalid("wavelet removal index is out of bounds"));
        }
        let (root, removed) = remove_digit_node(
            self.root
                .as_ref()
                .ok_or_else(|| invalid("wavelet rope is empty"))?,
            index,
        )?;
        Ok((Self { root }, removed))
    }

    fn rank_digit(
        &self,
        end: u64,
        digit: usize,
        work: &mut usize,
    ) -> Result<u64, AxisGeometryError> {
        if end > self.len() || digit >= WAVELET_RADIX {
            return Err(AxisGeometryError::IndexOutOfBounds);
        }
        prefix_digit_count(self.root.as_ref(), end, digit, work)
    }

    fn range_aggregate(
        &self,
        start: u64,
        end: u64,
        work: &mut usize,
    ) -> Result<DigitAggregate, AxisGeometryError> {
        if end < start || end > self.len() {
            return Err(AxisGeometryError::InvalidRange);
        }
        query_digit_range(self.root.as_ref(), 0, start, end, work)
    }

    #[cfg(test)]
    fn height(&self) -> u16 {
        self.root.as_ref().map_or(0, digit_height)
    }

    #[cfg(test)]
    fn storage_nodes(&self) -> usize {
        digit_storage_nodes(self.root.as_ref())
    }
}

fn make_digit_leaf(entries: Vec<WaveletEntry>) -> Result<Arc<DigitNode>, TableDataError> {
    if entries.is_empty() || entries.len() > DIGIT_LEAF_CAPACITY {
        return Err(invalid("invalid wavelet leaf size"));
    }
    let aggregate = DigitAggregate::from_entries(&entries)?;
    Ok(Arc::new(DigitNode::Leaf {
        entries: entries.into(),
        aggregate,
    }))
}

fn make_digit_branch(
    left: Arc<DigitNode>,
    right: Arc<DigitNode>,
) -> Result<Arc<DigitNode>, TableDataError> {
    let height = digit_height(&left)
        .max(digit_height(&right))
        .checked_add(1)
        .ok_or_else(|| invalid("wavelet rope height exhausted"))?;
    let len = digit_len(&left)
        .checked_add(digit_len(&right))
        .ok_or_else(|| invalid("wavelet rope length exhausted"))?;
    let aggregate = DigitAggregate::combine(digit_aggregate(&left), digit_aggregate(&right))?;
    Ok(Arc::new(DigitNode::Branch {
        left,
        right,
        height,
        len,
        aggregate,
    }))
}

fn build_digit_balanced(nodes: &[Arc<DigitNode>]) -> Result<Arc<DigitNode>, TableDataError> {
    if nodes.len() == 1 {
        return Ok(Arc::clone(&nodes[0]));
    }
    let middle = nodes.len() / 2;
    make_digit_branch(
        build_digit_balanced(&nodes[..middle])?,
        build_digit_balanced(&nodes[middle..])?,
    )
}

fn insert_digit_node(
    node: &Arc<DigitNode>,
    index: u64,
    entry: WaveletEntry,
) -> Result<Arc<DigitNode>, TableDataError> {
    match node.as_ref() {
        DigitNode::Leaf { entries, .. } => {
            let index =
                usize::try_from(index).map_err(|_| invalid("wavelet leaf index exceeds usize"))?;
            if index > entries.len() {
                return Err(invalid("wavelet insertion index is out of bounds"));
            }
            let mut updated = entries.to_vec();
            updated.insert(index, entry);
            if updated.len() <= DIGIT_LEAF_CAPACITY {
                make_digit_leaf(updated)
            } else {
                let middle = updated.len() / 2;
                make_digit_branch(
                    make_digit_leaf(updated[..middle].to_vec())?,
                    make_digit_leaf(updated[middle..].to_vec())?,
                )
            }
        }
        DigitNode::Branch { left, right, .. } => {
            let left_len = digit_len(left);
            if index <= left_len {
                digit_rebalance(insert_digit_node(left, index, entry)?, Arc::clone(right))
            } else {
                digit_rebalance(
                    Arc::clone(left),
                    insert_digit_node(right, index - left_len, entry)?,
                )
            }
        }
    }
}

fn remove_digit_node(
    node: &Arc<DigitNode>,
    index: u64,
) -> Result<(Option<Arc<DigitNode>>, WaveletEntry), TableDataError> {
    match node.as_ref() {
        DigitNode::Leaf { entries, .. } => {
            let index =
                usize::try_from(index).map_err(|_| invalid("wavelet leaf index exceeds usize"))?;
            if index >= entries.len() {
                return Err(invalid("wavelet removal index is out of bounds"));
            }
            let mut updated = entries.to_vec();
            let removed = updated.remove(index);
            let root = if updated.is_empty() {
                None
            } else {
                Some(make_digit_leaf(updated)?)
            };
            Ok((root, removed))
        }
        DigitNode::Branch { left, right, .. } => {
            let left_len = digit_len(left);
            if index < left_len {
                let (left, removed) = remove_digit_node(left, index)?;
                let root = match left {
                    Some(left) => Some(digit_rebalance(left, Arc::clone(right))?),
                    None => Some(Arc::clone(right)),
                };
                Ok((root, removed))
            } else {
                let (right, removed) = remove_digit_node(right, index - left_len)?;
                let root = match right {
                    Some(right) => Some(digit_rebalance(Arc::clone(left), right)?),
                    None => Some(Arc::clone(left)),
                };
                Ok((root, removed))
            }
        }
    }
}

fn digit_rebalance(
    left: Arc<DigitNode>,
    right: Arc<DigitNode>,
) -> Result<Arc<DigitNode>, TableDataError> {
    let balance = i32::from(digit_height(&left)) - i32::from(digit_height(&right));
    if balance > 1 {
        let (left_left, left_right) =
            digit_children(&left).ok_or_else(|| invalid("invalid left-heavy wavelet rope"))?;
        let left = if digit_height(&left_left) < digit_height(&left_right) {
            digit_rotate_left(left)?
        } else {
            left
        };
        return digit_rotate_right(make_digit_branch(left, right)?);
    }
    if balance < -1 {
        let (right_left, right_right) =
            digit_children(&right).ok_or_else(|| invalid("invalid right-heavy wavelet rope"))?;
        let right = if digit_height(&right_right) < digit_height(&right_left) {
            digit_rotate_right(right)?
        } else {
            right
        };
        return digit_rotate_left(make_digit_branch(left, right)?);
    }
    make_digit_branch(left, right)
}

fn digit_rotate_left(root: Arc<DigitNode>) -> Result<Arc<DigitNode>, TableDataError> {
    let (left, pivot) = digit_children(&root).ok_or_else(|| invalid("invalid wavelet rotation"))?;
    let (pivot_left, pivot_right) =
        digit_children(&pivot).ok_or_else(|| invalid("invalid wavelet pivot"))?;
    make_digit_branch(make_digit_branch(left, pivot_left)?, pivot_right)
}

fn digit_rotate_right(root: Arc<DigitNode>) -> Result<Arc<DigitNode>, TableDataError> {
    let (pivot, right) =
        digit_children(&root).ok_or_else(|| invalid("invalid wavelet rotation"))?;
    let (pivot_left, pivot_right) =
        digit_children(&pivot).ok_or_else(|| invalid("invalid wavelet pivot"))?;
    make_digit_branch(pivot_left, make_digit_branch(pivot_right, right)?)
}

fn digit_children(node: &Arc<DigitNode>) -> Option<(Arc<DigitNode>, Arc<DigitNode>)> {
    match node.as_ref() {
        DigitNode::Branch { left, right, .. } => Some((Arc::clone(left), Arc::clone(right))),
        DigitNode::Leaf { .. } => None,
    }
}

fn digit_height(node: &Arc<DigitNode>) -> u16 {
    match node.as_ref() {
        DigitNode::Leaf { .. } => 1,
        DigitNode::Branch { height, .. } => *height,
    }
}

fn digit_len(node: &Arc<DigitNode>) -> u64 {
    match node.as_ref() {
        DigitNode::Leaf { entries, .. } => entries.len() as u64,
        DigitNode::Branch { len, .. } => *len,
    }
}

fn digit_aggregate(node: &Arc<DigitNode>) -> DigitAggregate {
    match node.as_ref() {
        DigitNode::Leaf { aggregate, .. } | DigitNode::Branch { aggregate, .. } => *aggregate,
    }
}

#[cfg(test)]
fn digit_storage_nodes(node: Option<&Arc<DigitNode>>) -> usize {
    node.map_or(0, |node| match node.as_ref() {
        DigitNode::Leaf { .. } => 1,
        DigitNode::Branch { left, right, .. } => 1_usize
            .saturating_add(digit_storage_nodes(Some(left)))
            .saturating_add(digit_storage_nodes(Some(right))),
    })
}

fn prefix_digit_count(
    node: Option<&Arc<DigitNode>>,
    end: u64,
    digit: usize,
    work: &mut usize,
) -> Result<u64, AxisGeometryError> {
    let Some(node) = node else {
        return Ok(0);
    };
    *work = work.saturating_add(1);
    if end == 0 {
        return Ok(0);
    }
    if end >= digit_len(node) {
        return Ok(digit_aggregate(node).counts[digit]);
    }
    match node.as_ref() {
        DigitNode::Leaf { entries, .. } => {
            let end = usize::try_from(end).map_err(|_| AxisGeometryError::IndexOutOfBounds)?;
            Ok(entries[..end]
                .iter()
                .filter(|entry| usize::from(entry.digit) == digit)
                .count() as u64)
        }
        DigitNode::Branch { left, right, .. } => {
            let left_len = digit_len(left);
            if end <= left_len {
                prefix_digit_count(Some(left), end, digit, work)
            } else {
                digit_aggregate(left).counts[digit]
                    .checked_add(prefix_digit_count(
                        Some(right),
                        end - left_len,
                        digit,
                        work,
                    )?)
                    .ok_or(AxisGeometryError::IndexOverflow)
            }
        }
    }
}

fn query_digit_range(
    node: Option<&Arc<DigitNode>>,
    node_start: u64,
    query_start: u64,
    query_end: u64,
    work: &mut usize,
) -> Result<DigitAggregate, AxisGeometryError> {
    let Some(node) = node else {
        return Ok(DigitAggregate::default());
    };
    *work = work.saturating_add(1);
    let node_end = node_start
        .checked_add(digit_len(node))
        .ok_or(AxisGeometryError::IndexOverflow)?;
    if query_end <= node_start || node_end <= query_start {
        return Ok(DigitAggregate::default());
    }
    if query_start <= node_start && node_end <= query_end {
        return Ok(digit_aggregate(node));
    }
    match node.as_ref() {
        DigitNode::Leaf { entries, .. } => {
            let local_start = usize::try_from(query_start.saturating_sub(node_start))
                .map_err(|_| AxisGeometryError::IndexOutOfBounds)?
                .min(entries.len());
            let local_end = usize::try_from(query_end.saturating_sub(node_start))
                .map_err(|_| AxisGeometryError::IndexOutOfBounds)?
                .min(entries.len());
            DigitAggregate::from_entries(&entries[local_start..local_end])
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)
        }
        DigitNode::Branch { left, right, .. } => {
            let right_start = node_start
                .checked_add(digit_len(left))
                .ok_or(AxisGeometryError::IndexOverflow)?;
            let mut aggregate =
                query_digit_range(Some(left), node_start, query_start, query_end, work)?;
            aggregate.add_assign_checked(query_digit_range(
                Some(right),
                right_start,
                query_start,
                query_end,
                work,
            )?)?;
            Ok(aggregate)
        }
    }
}

#[derive(Clone)]
struct WeightedWavelet {
    levels: Arc<[DigitRope]>,
    coordinate_count: u64,
    len: u64,
}

impl WeightedWavelet {
    fn build(points: Vec<Arc<WavePoint>>, coordinate_count: usize) -> Result<Self, TableDataError> {
        let coordinate_count = u64::try_from(coordinate_count)
            .map_err(|_| invalid("wavelet coordinate count exceeds u64"))?;
        let level_count = wavelet_level_count(coordinate_count);
        let len =
            u64::try_from(points.len()).map_err(|_| invalid("wavelet point count exceeds u64"))?;
        let mut current = points;
        let mut levels = Vec::with_capacity(level_count as usize);
        for level in 0..level_count {
            let entries: Vec<_> = current
                .iter()
                .map(|point| WaveletEntry {
                    digit: wavelet_digit(point.coordinate, level, level_count),
                    point: Arc::clone(point),
                })
                .collect();
            levels.push(DigitRope::build(&entries)?);
            let mut buckets: [Vec<Arc<WavePoint>>; WAVELET_RADIX] =
                std::array::from_fn(|_| Vec::new());
            for point in current {
                let digit = usize::from(wavelet_digit(point.coordinate, level, level_count));
                buckets[digit].push(point);
            }
            current = buckets.into_iter().flatten().collect();
        }
        Ok(Self {
            levels: levels.into(),
            coordinate_count,
            len,
        })
    }

    fn insert(&self, mut position: u64, point: Arc<WavePoint>) -> Result<Self, TableDataError> {
        if position > self.len {
            return Err(invalid("wavelet insertion position is out of bounds"));
        }
        let level_count = u32::try_from(self.levels.len())
            .map_err(|_| invalid("wavelet level count exceeds u32"))?;
        let mut levels = self.levels.to_vec();
        for (level_index, level) in levels.iter_mut().enumerate() {
            let level_u32 = u32::try_from(level_index)
                .map_err(|_| invalid("wavelet level index exceeds u32"))?;
            let digit = usize::from(wavelet_digit(point.coordinate, level_u32, level_count));
            let total = level.total();
            let offset = total.counts[..digit].iter().try_fold(0_u64, |sum, count| {
                sum.checked_add(*count)
                    .ok_or_else(|| invalid("wavelet offset exhausted"))
            })?;
            let mut ignored_work = 0;
            let rank = level
                .rank_digit(position, digit, &mut ignored_work)
                .map_err(|error| invalid(format!("invalid wavelet rank: {error}")))?;
            *level = level.insert(
                position,
                WaveletEntry {
                    digit: digit as u8,
                    point: Arc::clone(&point),
                },
            )?;
            position = offset
                .checked_add(rank)
                .ok_or_else(|| invalid("wavelet insertion position exhausted"))?;
        }
        Ok(Self {
            levels: levels.into(),
            coordinate_count: self.coordinate_count,
            len: self
                .len
                .checked_add(1)
                .ok_or_else(|| invalid("wavelet length exhausted"))?,
        })
    }

    fn remove(&self, mut position: u64) -> Result<(Self, Arc<WavePoint>), TableDataError> {
        if position >= self.len {
            return Err(invalid("wavelet removal position is out of bounds"));
        }
        let mut levels = self.levels.to_vec();
        let mut removed_point = None;
        for level in &mut levels {
            let total = level.total();
            let (updated, removed) = level.remove(position)?;
            let digit = usize::from(removed.digit);
            if let Some(point) = removed_point.as_ref() {
                if !Arc::ptr_eq(point, &removed.point) {
                    return Err(invalid("wavelet levels disagree on removed point"));
                }
            } else {
                removed_point = Some(Arc::clone(&removed.point));
            }
            let offset = total.counts[..digit].iter().try_fold(0_u64, |sum, count| {
                sum.checked_add(*count)
                    .ok_or_else(|| invalid("wavelet offset exhausted"))
            })?;
            let mut ignored_work = 0;
            let rank = level
                .rank_digit(position, digit, &mut ignored_work)
                .map_err(|error| invalid(format!("invalid wavelet rank: {error}")))?;
            *level = updated;
            position = offset
                .checked_add(rank)
                .ok_or_else(|| invalid("wavelet removal position exhausted"))?;
        }
        Ok((
            Self {
                levels: levels.into(),
                coordinate_count: self.coordinate_count,
                len: self.len - 1,
            },
            removed_point.ok_or_else(|| invalid("wavelet has no levels"))?,
        ))
    }

    fn query_le(
        &self,
        mut start: u64,
        mut end: u64,
        coordinate: u64,
    ) -> Result<(EventDelta, usize), AxisGeometryError> {
        if end < start || end > self.len || coordinate >= self.coordinate_count {
            return Err(AxisGeometryError::InvalidRange);
        }
        if start == end || self.levels.is_empty() {
            return Ok((EventDelta::default(), 1));
        }
        let level_count =
            u32::try_from(self.levels.len()).map_err(|_| AxisGeometryError::IndexOverflow)?;
        let mut result = EventDelta::default();
        let mut work = 0;
        for (level_index, level) in self.levels.iter().enumerate() {
            let level_index =
                u32::try_from(level_index).map_err(|_| AxisGeometryError::IndexOverflow)?;
            let digit = usize::from(wavelet_digit(coordinate, level_index, level_count));
            let range = level.range_aggregate(start, end, &mut work)?;
            for less_digit in 0..digit {
                result = result.combine_axis(range.delta(less_digit))?;
            }
            if level_index + 1 == level_count {
                result = result.combine_axis(range.delta(digit))?;
                break;
            }
            let total = level.total();
            let offset = total.counts[..digit]
                .iter()
                .try_fold(0_u64, |sum, count| sum.checked_add(*count))
                .ok_or(AxisGeometryError::IndexOverflow)?;
            let start_rank = level.rank_digit(start, digit, &mut work)?;
            let end_rank = level.rank_digit(end, digit, &mut work)?;
            start = offset
                .checked_add(start_rank)
                .ok_or(AxisGeometryError::IndexOverflow)?;
            end = offset
                .checked_add(end_rank)
                .ok_or(AxisGeometryError::IndexOverflow)?;
        }
        Ok((result, work))
    }

    #[cfg(test)]
    fn level_count(&self) -> usize {
        self.levels.len()
    }

    #[cfg(test)]
    fn max_rope_height(&self) -> u16 {
        self.levels.iter().map(DigitRope::height).max().unwrap_or(0)
    }

    #[cfg(test)]
    fn storage_nodes(&self) -> usize {
        self.levels
            .iter()
            .map(DigitRope::storage_nodes)
            .fold(0, usize::saturating_add)
    }

    #[cfg(test)]
    fn stored_level_entries(&self) -> u64 {
        self.levels
            .iter()
            .map(DigitRope::len)
            .try_fold(0_u64, u64::checked_add)
            .unwrap_or(u64::MAX)
    }
}

fn wavelet_level_count(coordinate_count: u64) -> u32 {
    if coordinate_count == 0 {
        0
    } else {
        let bits = u64::BITS - (coordinate_count - 1).leading_zeros();
        bits.div_ceil(WAVELET_RADIX_BITS).max(1)
    }
}

fn wavelet_digit(coordinate: u64, level: u32, level_count: u32) -> u8 {
    let shift = (level_count - level - 1) * WAVELET_RADIX_BITS;
    ((coordinate >> shift) & (WAVELET_RADIX as u64 - 1)) as u8
}

#[derive(Clone, Copy)]
struct OrderEntry {
    slot: SlotId,
    policy: CanonicalPolicy,
}

type OrderLink = Option<Arc<OrderNode>>;

#[derive(Clone)]
struct OrderNode {
    slot: SlotId,
    policy: CanonicalPolicy,
    left: OrderLink,
    right: OrderLink,
    height: u16,
    len: u64,
    floor_sum: ExactScalar,
    fixed_sum: ExactScalar,
    flex_count: u64,
    flex_weight_sum: ExactScalar,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChildSide {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ParentLink {
    parent: Option<SlotId>,
    side: Option<ChildSide>,
}

#[derive(Clone)]
struct OrderIndex {
    root: OrderLink,
    count: u64,
    nodes: SlotMap<Arc<OrderNode>>,
    parents: SlotMap<ParentLink>,
}

#[derive(Clone, Copy, Debug, Default)]
struct OrderRangeAggregate {
    floor_sum: ExactScalar,
    fixed_sum: ExactScalar,
    flex_count: u64,
}

impl OrderIndex {
    fn from_root(root: OrderLink, count: u64) -> Result<Self, TableDataError> {
        let mut nodes = SlotMap::default();
        let mut parents = SlotMap::default();
        if let Some(root) = root.as_ref() {
            install_full(root, None, None, &mut nodes, &mut parents)?;
        }
        Ok(Self {
            root,
            count,
            nodes,
            parents,
        })
    }

    fn with_root(
        &self,
        root: OrderLink,
        dirty: &FxHashSet<SlotId>,
    ) -> Result<Self, TableDataError> {
        let mut nodes = self.nodes.clone();
        let mut parents = self.parents.clone();
        if let Some(root) = root.as_ref() {
            repair_final(root, None, None, dirty, &mut nodes, &mut parents)?;
        }
        Ok(Self {
            root,
            count: self.count,
            nodes,
            parents,
        })
    }

    #[cfg(test)]
    fn height(&self) -> u16 {
        height(&self.root)
    }

    #[cfg(test)]
    fn storage_nodes(&self) -> usize {
        usize::try_from(self.count)
            .unwrap_or(usize::MAX)
            .saturating_add(self.nodes.storage_nodes())
            .saturating_add(self.parents.storage_nodes())
    }

    fn node(&self, slot: SlotId) -> Option<Arc<OrderNode>> {
        self.nodes
            .get(slot.get())
            .map(|stored| Arc::clone(stored.as_ref()))
    }

    fn select(&self, mut index: u64) -> Option<OrderEntry> {
        if index >= self.count {
            return None;
        }
        let mut node = self.root.as_ref()?;
        loop {
            let left = len(&node.left);
            match index.cmp(&left) {
                Ordering::Less => node = node.left.as_ref()?,
                Ordering::Equal => {
                    return Some(OrderEntry {
                        slot: node.slot,
                        policy: node.policy,
                    });
                }
                Ordering::Greater => {
                    index -= left + 1;
                    node = node.right.as_ref()?;
                }
            }
        }
    }

    fn rank_of(&self, slot: SlotId) -> Option<u64> {
        let node = self.node(slot)?;
        let mut rank = len(&node.left);
        let mut current = slot;
        loop {
            let link = self.parents.get(current.get())?;
            let Some(parent_slot) = link.parent else {
                return Some(rank);
            };
            let parent = self.node(parent_slot)?;
            if link.side == Some(ChildSide::Right) {
                rank = rank.checked_add(len(&parent.left))?.checked_add(1)?;
            }
            current = parent_slot;
        }
    }

    fn range_aggregate(
        &self,
        start: u64,
        end: u64,
    ) -> Result<(OrderRangeAggregate, usize), AxisGeometryError> {
        if end < start || end > self.count {
            return Err(AxisGeometryError::InvalidRange);
        }
        let mut work = 0;
        let aggregate = query_order_range(self.root.as_ref(), 0, start, end, &mut work)?;
        Ok((aggregate, work))
    }

    fn flex_prefix(&self, end: u64) -> Result<(u64, usize), TableDataError> {
        let (aggregate, work) = self
            .range_aggregate(0, end)
            .map_err(|error| invalid(format!("invalid flex-prefix query: {error}")))?;
        Ok((aggregate.flex_count, work))
    }

    #[cfg(test)]
    fn validate(&self) -> Result<(), String> {
        let aggregate = validate_node(self.root.as_ref(), None, None, self)?;
        if aggregate.len != self.count {
            return Err(format!(
                "root count mismatch: {} != {}",
                aggregate.len, self.count
            ));
        }
        for index in 0..self.count {
            let entry = self.select(index).ok_or("select missed an in-range slot")?;
            if self.rank_of(entry.slot) != Some(index) {
                return Err(format!("rank/select mismatch at {index}"));
            }
        }
        Ok(())
    }
}

fn query_order_range(
    node: Option<&Arc<OrderNode>>,
    node_start: u64,
    query_start: u64,
    query_end: u64,
    work: &mut usize,
) -> Result<OrderRangeAggregate, AxisGeometryError> {
    let Some(node) = node else {
        return Ok(OrderRangeAggregate::default());
    };
    *work = work.saturating_add(1);
    let node_end = node_start
        .checked_add(node.len)
        .ok_or(AxisGeometryError::IndexOverflow)?;
    if query_end <= node_start || node_end <= query_start {
        return Ok(OrderRangeAggregate::default());
    }
    if query_start <= node_start && node_end <= query_end {
        return Ok(OrderRangeAggregate {
            floor_sum: node.floor_sum,
            fixed_sum: node.fixed_sum,
            flex_count: node.flex_count,
        });
    }
    let left_len = len(&node.left);
    let own_index = node_start
        .checked_add(left_len)
        .ok_or(AxisGeometryError::IndexOverflow)?;
    let right_start = own_index
        .checked_add(1)
        .ok_or(AxisGeometryError::IndexOverflow)?;
    let left = query_order_range(node.left.as_ref(), node_start, query_start, query_end, work)?;
    let own = if query_start <= own_index && own_index < query_end {
        OrderRangeAggregate {
            floor_sum: ExactScalar::from_canonical(node.policy.floor)
                .map_err(|_| AxisGeometryError::UnrepresentableDistance)?,
            fixed_sum: if node.policy.is_flex() {
                ExactScalar::default()
            } else {
                ExactScalar::from_canonical(node.policy.floor)
                    .map_err(|_| AxisGeometryError::UnrepresentableDistance)?
            },
            flex_count: u64::from(node.policy.is_flex()),
        }
    } else {
        OrderRangeAggregate::default()
    };
    let right = query_order_range(
        node.right.as_ref(),
        right_start,
        query_start,
        query_end,
        work,
    )?;
    let floor_sum = left
        .floor_sum
        .checked_add(own.floor_sum)
        .and_then(|sum| sum.checked_add(right.floor_sum))
        .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
    let fixed_sum = left
        .fixed_sum
        .checked_add(own.fixed_sum)
        .and_then(|sum| sum.checked_add(right.fixed_sum))
        .map_err(|_| AxisGeometryError::UnrepresentableDistance)?;
    Ok(OrderRangeAggregate {
        floor_sum,
        fixed_sum,
        flex_count: left
            .flex_count
            .checked_add(own.flex_count)
            .and_then(|count| count.checked_add(right.flex_count))
            .ok_or(AxisGeometryError::IndexOverflow)?,
    })
}

fn install_full(
    node: &Arc<OrderNode>,
    parent: Option<SlotId>,
    side: Option<ChildSide>,
    nodes: &mut SlotMap<Arc<OrderNode>>,
    parents: &mut SlotMap<ParentLink>,
) -> Result<(), TableDataError> {
    *nodes = nodes.insert(node.slot.get(), Arc::clone(node))?;
    *parents = parents.insert(node.slot.get(), ParentLink { parent, side })?;
    if let Some(left) = node.left.as_ref() {
        install_full(left, Some(node.slot), Some(ChildSide::Left), nodes, parents)?;
    }
    if let Some(right) = node.right.as_ref() {
        install_full(
            right,
            Some(node.slot),
            Some(ChildSide::Right),
            nodes,
            parents,
        )?;
    }
    Ok(())
}

fn repair_final(
    node: &Arc<OrderNode>,
    parent: Option<SlotId>,
    side: Option<ChildSide>,
    dirty: &FxHashSet<SlotId>,
    nodes: &mut SlotMap<Arc<OrderNode>>,
    parents: &mut SlotMap<ParentLink>,
) -> Result<(), TableDataError> {
    *parents = parents.insert(node.slot.get(), ParentLink { parent, side })?;
    if !dirty.contains(&node.slot) {
        return Ok(());
    }
    *nodes = nodes.insert(node.slot.get(), Arc::clone(node))?;
    if let Some(left) = node.left.as_ref() {
        repair_final(
            left,
            Some(node.slot),
            Some(ChildSide::Left),
            dirty,
            nodes,
            parents,
        )?;
    }
    if let Some(right) = node.right.as_ref() {
        repair_final(
            right,
            Some(node.slot),
            Some(ChildSide::Right),
            dirty,
            nodes,
            parents,
        )?;
    }
    Ok(())
}

fn build_balanced(entries: &[OrderEntry]) -> Result<OrderLink, TableDataError> {
    if entries.is_empty() {
        return Ok(None);
    }
    let middle = entries.len() / 2;
    make_node(
        entries[middle],
        build_balanced(&entries[..middle])?,
        build_balanced(&entries[middle + 1..])?,
        None,
    )
    .map(Some)
}

fn make_node(
    entry: OrderEntry,
    left: OrderLink,
    right: OrderLink,
    dirty: Option<&mut FxHashSet<SlotId>>,
) -> Result<Arc<OrderNode>, TableDataError> {
    let height = height(&left)
        .max(height(&right))
        .checked_add(1)
        .ok_or_else(|| invalid("column order tree height exhausted"))?;
    let len = len(&left)
        .checked_add(len(&right))
        .and_then(|sum| sum.checked_add(1))
        .ok_or_else(|| invalid("column order tree length exhausted"))?;
    let own_floor = ExactScalar::from_canonical(entry.policy.floor).map_err(invalid)?;
    let floor_sum = sum_floor(&left)
        .checked_add(own_floor)
        .and_then(|sum| sum.checked_add(sum_floor(&right)))
        .map_err(invalid)?;
    let own_fixed = if entry.policy.is_flex() {
        ExactScalar::default()
    } else {
        own_floor
    };
    let fixed_sum = sum_fixed(&left)
        .checked_add(own_fixed)
        .and_then(|sum| sum.checked_add(sum_fixed(&right)))
        .map_err(invalid)?;
    let flex_count = flex_count(&left)
        .checked_add(flex_count(&right))
        .and_then(|sum| sum.checked_add(u64::from(entry.policy.is_flex())))
        .ok_or_else(|| invalid("column flex count exhausted"))?;
    let own_flex_weight = if entry.policy.is_flex() {
        ExactScalar::from_canonical(entry.policy.flex_weight).map_err(invalid)?
    } else {
        ExactScalar::default()
    };
    let flex_weight_sum = flex_weight_sum(&left)
        .checked_add(own_flex_weight)
        .and_then(|sum| sum.checked_add(flex_weight_sum(&right)))
        .map_err(invalid)?;
    if let Some(dirty) = dirty {
        dirty.insert(entry.slot);
    }
    Ok(Arc::new(OrderNode {
        slot: entry.slot,
        policy: entry.policy,
        left,
        right,
        height,
        len,
        floor_sum,
        fixed_sum,
        flex_count,
        flex_weight_sum,
    }))
}

fn insert_at(
    node: OrderLink,
    index: u64,
    entry: OrderEntry,
    dirty: &mut FxHashSet<SlotId>,
) -> Result<OrderLink, TableDataError> {
    let Some(node) = node else {
        if index != 0 {
            return Err(invalid("column insertion index is out of bounds"));
        }
        return make_node(entry, None, None, Some(dirty)).map(Some);
    };
    if index > node.len {
        return Err(invalid("column insertion index is out of bounds"));
    }
    let left_len = len(&node.left);
    if index <= left_len {
        let left = insert_at(node.left.clone(), index, entry, dirty)?;
        rebalance(
            OrderEntry {
                slot: node.slot,
                policy: node.policy,
            },
            left,
            node.right.clone(),
            dirty,
        )
        .map(Some)
    } else {
        let right = insert_at(node.right.clone(), index - left_len - 1, entry, dirty)?;
        rebalance(
            OrderEntry {
                slot: node.slot,
                policy: node.policy,
            },
            node.left.clone(),
            right,
            dirty,
        )
        .map(Some)
    }
}

fn remove_at(
    node: OrderLink,
    index: u64,
    dirty: &mut FxHashSet<SlotId>,
) -> Result<(OrderLink, OrderEntry), TableDataError> {
    let node = node.ok_or_else(|| invalid("column removal index is out of bounds"))?;
    if index >= node.len {
        return Err(invalid("column removal index is out of bounds"));
    }
    let left_len = len(&node.left);
    if index < left_len {
        let (left, removed) = remove_at(node.left.clone(), index, dirty)?;
        let root = rebalance(
            OrderEntry {
                slot: node.slot,
                policy: node.policy,
            },
            left,
            node.right.clone(),
            dirty,
        )?;
        return Ok((Some(root), removed));
    }
    if index > left_len {
        let (right, removed) = remove_at(node.right.clone(), index - left_len - 1, dirty)?;
        let root = rebalance(
            OrderEntry {
                slot: node.slot,
                policy: node.policy,
            },
            node.left.clone(),
            right,
            dirty,
        )?;
        return Ok((Some(root), removed));
    }

    let removed = OrderEntry {
        slot: node.slot,
        policy: node.policy,
    };
    match (node.left.clone(), node.right.clone()) {
        (None, right) => Ok((right, removed)),
        (left, None) => Ok((left, removed)),
        (left, Some(right)) => {
            let (right, successor) = pop_min(right, dirty)?;
            let root = rebalance(successor, left, right, dirty)?;
            Ok((Some(root), removed))
        }
    }
}

fn pop_min(
    node: Arc<OrderNode>,
    dirty: &mut FxHashSet<SlotId>,
) -> Result<(OrderLink, OrderEntry), TableDataError> {
    if node.left.is_none() {
        return Ok((
            node.right.clone(),
            OrderEntry {
                slot: node.slot,
                policy: node.policy,
            },
        ));
    }
    let (left, minimum) = pop_min(node.left.clone().expect("checked left"), dirty)?;
    let root = rebalance(
        OrderEntry {
            slot: node.slot,
            policy: node.policy,
        },
        left,
        node.right.clone(),
        dirty,
    )?;
    Ok((Some(root), minimum))
}

fn update_at(
    node: OrderLink,
    index: u64,
    policy: CanonicalPolicy,
    dirty: &mut FxHashSet<SlotId>,
) -> Result<OrderLink, TableDataError> {
    let node = node.ok_or_else(|| invalid("column update index is out of bounds"))?;
    if index >= node.len {
        return Err(invalid("column update index is out of bounds"));
    }
    let left_len = len(&node.left);
    let (left, right, node_policy) = match index.cmp(&left_len) {
        Ordering::Less => (
            update_at(node.left.clone(), index, policy, dirty)?,
            node.right.clone(),
            node.policy,
        ),
        Ordering::Greater => (
            node.left.clone(),
            update_at(node.right.clone(), index - left_len - 1, policy, dirty)?,
            node.policy,
        ),
        Ordering::Equal => (node.left.clone(), node.right.clone(), policy),
    };
    make_node(
        OrderEntry {
            slot: node.slot,
            policy: node_policy,
        },
        left,
        right,
        Some(dirty),
    )
    .map(Some)
}

fn rebalance(
    entry: OrderEntry,
    left: OrderLink,
    right: OrderLink,
    dirty: &mut FxHashSet<SlotId>,
) -> Result<Arc<OrderNode>, TableDataError> {
    let balance = i32::from(height(&left)) - i32::from(height(&right));
    if balance > 1 {
        let left_root = left.as_ref().expect("left-heavy tree has a left root");
        let left = if height(&left_root.left) < height(&left_root.right) {
            Some(rotate_left(Arc::clone(left_root), dirty)?)
        } else {
            left
        };
        let root = make_node(entry, left, right, Some(dirty))?;
        return rotate_right(root, dirty);
    }
    if balance < -1 {
        let right_root = right.as_ref().expect("right-heavy tree has a right root");
        let right = if height(&right_root.right) < height(&right_root.left) {
            Some(rotate_right(Arc::clone(right_root), dirty)?)
        } else {
            right
        };
        let root = make_node(entry, left, right, Some(dirty))?;
        return rotate_left(root, dirty);
    }
    make_node(entry, left, right, Some(dirty))
}

fn rotate_left(
    root: Arc<OrderNode>,
    dirty: &mut FxHashSet<SlotId>,
) -> Result<Arc<OrderNode>, TableDataError> {
    let pivot = root
        .right
        .as_ref()
        .ok_or_else(|| invalid("invalid left rotation"))?;
    let left = make_node(
        OrderEntry {
            slot: root.slot,
            policy: root.policy,
        },
        root.left.clone(),
        pivot.left.clone(),
        Some(dirty),
    )?;
    make_node(
        OrderEntry {
            slot: pivot.slot,
            policy: pivot.policy,
        },
        Some(left),
        pivot.right.clone(),
        Some(dirty),
    )
}

fn rotate_right(
    root: Arc<OrderNode>,
    dirty: &mut FxHashSet<SlotId>,
) -> Result<Arc<OrderNode>, TableDataError> {
    let pivot = root
        .left
        .as_ref()
        .ok_or_else(|| invalid("invalid right rotation"))?;
    let right = make_node(
        OrderEntry {
            slot: root.slot,
            policy: root.policy,
        },
        pivot.right.clone(),
        root.right.clone(),
        Some(dirty),
    )?;
    make_node(
        OrderEntry {
            slot: pivot.slot,
            policy: pivot.policy,
        },
        pivot.left.clone(),
        Some(right),
        Some(dirty),
    )
}

fn height(node: &OrderLink) -> u16 {
    node.as_ref().map_or(0, |node| node.height)
}

fn len(node: &OrderLink) -> u64 {
    node.as_ref().map_or(0, |node| node.len)
}

fn sum_floor(node: &OrderLink) -> ExactScalar {
    node.as_ref()
        .map_or(ExactScalar::default(), |node| node.floor_sum)
}

fn sum_fixed(node: &OrderLink) -> ExactScalar {
    node.as_ref()
        .map_or(ExactScalar::default(), |node| node.fixed_sum)
}

fn flex_count(node: &OrderLink) -> u64 {
    node.as_ref().map_or(0, |node| node.flex_count)
}

fn flex_weight_sum(node: &OrderLink) -> ExactScalar {
    node.as_ref()
        .map_or(ExactScalar::default(), |node| node.flex_weight_sum)
}

fn checked_sum(values: impl IntoIterator<Item = f64>) -> Result<f64, TableDataError> {
    let mut total = 0.0;
    for value in values {
        total += value;
        if !total.is_finite() {
            return Err(invalid("column geometry sum is not representable"));
        }
    }
    Ok(total)
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct ValidatedAggregate {
    height: u16,
    len: u64,
    floor_sum: ExactScalar,
    fixed_sum: ExactScalar,
    flex_count: u64,
    flex_weight_sum: ExactScalar,
}

#[cfg(test)]
fn validate_node(
    node: Option<&Arc<OrderNode>>,
    parent: Option<SlotId>,
    side: Option<ChildSide>,
    order: &OrderIndex,
) -> Result<ValidatedAggregate, String> {
    let Some(node) = node else {
        return Ok(ValidatedAggregate {
            height: 0,
            len: 0,
            floor_sum: ExactScalar::default(),
            fixed_sum: ExactScalar::default(),
            flex_count: 0,
            flex_weight_sum: ExactScalar::default(),
        });
    };
    let stored = order
        .node(node.slot)
        .ok_or_else(|| format!("missing node map entry for {}", node.slot.get()))?;
    if !Arc::ptr_eq(&stored, node) {
        return Err(format!("stale node map entry for {}", node.slot.get()));
    }
    let link = order
        .parents
        .get(node.slot.get())
        .ok_or_else(|| format!("missing parent entry for {}", node.slot.get()))?;
    if link.parent != parent || link.side != side {
        return Err(format!("wrong parent entry for {}", node.slot.get()));
    }
    let left = validate_node(
        node.left.as_ref(),
        Some(node.slot),
        Some(ChildSide::Left),
        order,
    )?;
    let right = validate_node(
        node.right.as_ref(),
        Some(node.slot),
        Some(ChildSide::Right),
        order,
    )?;
    if left.height.abs_diff(right.height) > 1 {
        return Err(format!("AVL balance violation at {}", node.slot.get()));
    }
    let height = left.height.max(right.height) + 1;
    let len = left.len + right.len + 1;
    let own_floor = ExactScalar::from_canonical(node.policy.floor).map_err(str::to_owned)?;
    let floor_sum = left
        .floor_sum
        .checked_add(own_floor)
        .and_then(|sum| sum.checked_add(right.floor_sum))
        .map_err(str::to_owned)?;
    let own_fixed = if node.policy.is_flex() {
        ExactScalar::default()
    } else {
        own_floor
    };
    let fixed_sum = left
        .fixed_sum
        .checked_add(own_fixed)
        .and_then(|sum| sum.checked_add(right.fixed_sum))
        .map_err(str::to_owned)?;
    let flex_count = left.flex_count + right.flex_count + u64::from(node.policy.is_flex());
    let own_flex_weight = if node.policy.is_flex() {
        ExactScalar::from_canonical(node.policy.flex_weight).map_err(str::to_owned)?
    } else {
        ExactScalar::default()
    };
    let flex_weight_sum = left
        .flex_weight_sum
        .checked_add(own_flex_weight)
        .and_then(|sum| sum.checked_add(right.flex_weight_sum))
        .map_err(str::to_owned)?;
    if node.height != height
        || node.len != len
        || node.flex_count != flex_count
        || node.floor_sum != floor_sum
        || node.fixed_sum != fixed_sum
        || node.flex_weight_sum != flex_weight_sum
    {
        return Err(format!("aggregate mismatch at {}", node.slot.get()));
    }
    Ok(ValidatedAggregate {
        height,
        len,
        floor_sum,
        fixed_sum,
        flex_count,
        flex_weight_sum,
    })
}

fn invalid(message: impl Into<Arc<str>>) -> TableDataError {
    TableDataError::invalid(message)
}

#[cfg(test)]
mod tests {
    use kui::composites::{AxisRange, TableIndex};

    use super::*;

    fn mixed_policies(count: usize) -> Vec<ColumnPolicy> {
        (0..count)
            .map(|index| match index % 4 {
                0 => ColumnPolicy::Fixed {
                    width: 10.0 + (index % 17) as f64,
                },
                _ => ColumnPolicy::Flex {
                    weight: (index % 5 + 1) as f64,
                    min: (index % 13) as f64,
                },
            })
            .collect()
    }

    fn assert_inverse(index: &ColumnIndex, expected: &[SlotId]) {
        assert_eq!(index.count(), TableIndex::new(expected.len() as u64));
        for (position, slot) in expected.iter().copied().enumerate() {
            let position = TableIndex::new(position as u64);
            assert_eq!(index.slot_at(position), Some(slot));
            assert_eq!(
                index.rank_of(slot),
                Some(position),
                "rank mismatch for slot {} at expected position {}",
                slot.get(),
                position.get()
            );
        }
        index.validate_invariants().unwrap();
    }

    #[test]
    fn exact_scalar_rounds_once_and_preserves_a_low_residual_pair() {
        let one = ExactScalar::from_canonical(1.0).unwrap();
        let large = ExactScalar::from_canonical(2_f64.powi(53)).unwrap();

        assert_eq!(
            large.checked_add(one).unwrap().to_f64().unwrap(),
            2_f64.powi(53)
        );
        assert_eq!(
            large
                .checked_add(one)
                .unwrap()
                .checked_add(one)
                .unwrap()
                .to_f64()
                .unwrap(),
            2_f64.powi(53) + 2.0,
        );

        let maximum = ExactScalar::from_canonical(f64::from(f32::MAX)).unwrap();
        let (high, low) = maximum.checked_add(one).unwrap().to_f64_pair().unwrap();
        assert_eq!(high, f64::from(f32::MAX));
        assert_eq!(low, 1.0);

        let rounded_up = large.checked_add(one.checked_mul_u64(3).unwrap()).unwrap();
        let (high, low) = rounded_up.to_f64_pair().unwrap();
        assert_eq!(high, 2_f64.powi(53) + 4.0);
        assert_eq!(low, -1.0);
    }

    #[test]
    fn persistent_rank_select_move_and_update_preserve_old_roots() {
        let original = ColumnIndex::build(mixed_policies(64)).unwrap();
        let original_order: Vec<_> = (0..64)
            .map(|index| original.slot_at(TableIndex::new(index)).unwrap())
            .collect();
        let moved_slot = original_order[63];
        let before = original_order[0];
        let moved = original.move_before(moved_slot, Some(before)).unwrap();
        let updated = moved
            .update_policy(original_order[10], ColumnPolicy::Fixed { width: 19.0 })
            .unwrap();

        assert_inverse(&original, &original_order);
        let mut moved_order = original_order.clone();
        let tail = moved_order.pop().unwrap();
        moved_order.insert(0, tail);
        assert_inverse(&moved, &moved_order);
        assert_inverse(&updated, &moved_order);
        assert_eq!(
            original.policy(original_order[10]),
            Some(mixed_policies(64)[10])
        );
        assert_eq!(
            updated.policy(original_order[10]),
            Some(ColumnPolicy::Fixed { width: 19.0 })
        );
        assert!(updated.fixed_and_min_total() > 0.0);
        assert!(updated.flex_weight_total() > 0.0);
        assert!(updated.diagnostics().last_rebuilt_order_nodes < 512);
    }

    #[test]
    fn seeded_order_core_stays_inverse_balanced_and_history_independent() {
        let defaults = mixed_policies(257);
        let original = ColumnIndex::build(defaults.clone()).unwrap();
        let mut index = original.clone();
        let mut dense: Vec<_> = defaults
            .iter()
            .copied()
            .enumerate()
            .map(|(slot, policy)| (SlotId::new(slot as u64), policy))
            .collect();
        let mut random = 0xD1B5_4A32_D192_ED03_u64;
        for operation in 0..5_000_u64 {
            random ^= random << 7;
            random ^= random >> 9;
            random ^= random << 8;
            let from = random as usize % dense.len();
            let slot = dense[from].0;
            if operation % 3 == 0 {
                let policy = if operation % 2 == 0 {
                    ColumnPolicy::Fixed {
                        width: 1.0 + (random % 113) as f64,
                    }
                } else {
                    defaults[slot.get() as usize]
                };
                index = index.update_policy(slot, policy).unwrap();
                dense[from].1 = index.policy(slot).unwrap();
            } else {
                let before_index = random.rotate_left(23) as usize % (dense.len() + 1);
                let before = (before_index < dense.len()).then(|| dense[before_index].0);
                index = index.move_before(slot, before).unwrap();
                if before != Some(slot) {
                    let item = dense.remove(from);
                    let target = before
                        .and_then(|target| dense.iter().position(|entry| entry.0 == target))
                        .unwrap_or(dense.len());
                    dense.insert(target, item);
                }
            }
            assert!(index.diagnostics().last_rebuilt_order_nodes < 512);
            if operation % 97 == 0 {
                let order: Vec<_> = dense.iter().map(|entry| entry.0).collect();
                assert_inverse(&index, &order);
            }
        }
        let order: Vec<_> = dense.iter().map(|entry| entry.0).collect();
        assert_inverse(&index, &order);
        let original_order: Vec<_> = (0..257)
            .map(|position| original.slot_at(TableIndex::new(position)).unwrap())
            .collect();
        assert_inverse(&original, &original_order);
    }

    #[test]
    fn catalog_rejects_new_flex_coordinates_and_rebuild_accepts_them() {
        let default = ColumnPolicy::Flex {
            weight: 1.0,
            min: 3.0,
        };
        let index = ColumnIndex::build(vec![default, ColumnPolicy::Fixed { width: 9.0 }]).unwrap();
        let flex = index.slot_at(TableIndex::ZERO).unwrap();
        let fixed = index.slot_at(TableIndex::new(1)).unwrap();
        assert!(
            index
                .update_policy(
                    flex,
                    ColumnPolicy::Flex {
                        weight: 7.0,
                        min: 19.0,
                    },
                )
                .is_err()
        );
        assert_eq!(index.policy(flex), Some(default));
        assert_inverse(&index, &[flex, fixed]);

        let overridden = ColumnIndex::build_with_catalog(
            vec![ColumnPolicy::Fixed { width: 20.0 }],
            vec![default],
        )
        .unwrap();
        let slot = overridden.slot_at(TableIndex::ZERO).unwrap();
        assert!(overridden.update_policy(slot, default).is_ok());

        let rebuilt = ColumnIndex::build(vec![ColumnPolicy::Flex {
            weight: 7.0,
            min: 19.0,
        }])
        .unwrap();
        assert_eq!(
            rebuilt.policy(SlotId::new(0)),
            Some(ColumnPolicy::Flex {
                weight: 7.0,
                min: 19.0,
            })
        );

        let adjacent = ColumnIndex::build(vec![
            ColumnPolicy::Fixed { width: 1.0 },
            ColumnPolicy::Fixed { width: 2.0 },
        ])
        .unwrap();
        let first = adjacent.slot_at(TableIndex::ZERO).unwrap();
        let second = adjacent.slot_at(TableIndex::new(1)).unwrap();
        let no_op = adjacent.move_before(first, Some(second)).unwrap();
        assert_eq!(no_op.diagnostics().last_rebuilt_order_nodes, 0);
        assert_inverse(&no_op, &[first, second]);
    }

    #[test]
    fn seeded_mixed_moves_and_updates_match_a_dense_oracle() {
        let policies = mixed_policies(257);
        let defaults = policies.clone();
        let mut index = ColumnIndex::build(policies.clone()).unwrap();
        let mut dense: Vec<_> = policies
            .into_iter()
            .enumerate()
            .map(|(slot, _)| {
                let slot = SlotId::new(slot as u64);
                (slot, index.policy(slot).unwrap())
            })
            .collect();
        let mut random = 0xA076_1D64_78BD_642F_u64;

        for operation in 0..5_000 {
            random ^= random << 7;
            random ^= random >> 9;
            random ^= random << 8;
            let from = random as usize % dense.len();
            if operation % 3 != 0 {
                random = random.rotate_left(17);
                let before = random as usize % (dense.len() + 1);
                let slot = dense[from].0;
                let before_slot = (before < dense.len()).then(|| dense[before].0);
                index = index.move_before(slot, before_slot).unwrap();
                if before_slot != Some(slot) {
                    let item = dense.remove(from);
                    let target = before_slot
                        .and_then(|target| dense.iter().position(|entry| entry.0 == target))
                        .unwrap_or(dense.len());
                    dense.insert(target, item);
                }
            } else {
                let slot = dense[from].0;
                let policy = if operation % 2 == 0 {
                    ColumnPolicy::Fixed {
                        width: 1.0 + (random % 97) as f64,
                    }
                } else {
                    defaults[slot.get() as usize]
                };
                index = index.update_policy(slot, policy).unwrap();
                dense[from].1 = index.policy(slot).unwrap();
            }

            if operation % 97 == 0 {
                let order: Vec<_> = dense.iter().map(|entry| entry.0).collect();
                assert_inverse(&index, &order);
                for &(slot, policy) in dense.iter().step_by(19) {
                    assert_eq!(index.policy(slot), Some(policy));
                }
                let display_policies: Vec<_> = dense.iter().map(|entry| entry.1).collect();
                let constraint = 500.0 + (random % 20_000) as f64;
                let layout = index.solve(constraint).unwrap();
                let expected = naive_widths(&display_policies, constraint);
                for start in [0, 1, 31, 128, 256] {
                    let end = (start + 17).min(expected.len());
                    if start <= end {
                        let actual = layout
                            .range_extent(AxisRange::from_u64(start as u64, end as u64).unwrap())
                            .unwrap();
                        let wanted: f64 = expected[start..end].iter().sum();
                        assert!((actual - wanted).abs() < 1e-7);
                    }
                }
            }
        }
        let order: Vec<_> = dense.iter().map(|entry| entry.0).collect();
        assert_inverse(&index, &order);
    }

    fn naive_widths(policies: &[ColumnPolicy], constraint: f64) -> Vec<f64> {
        let epsilon = COLUMN_EXTENT_EPSILON;
        let maximum = COLUMN_EXTENT_MAX;
        let mut widths = vec![0.0; policies.len()];
        let mut fixed = 0.0;
        let mut flex = Vec::new();
        for (index, policy) in policies.iter().copied().enumerate() {
            match policy {
                ColumnPolicy::Fixed { width } => {
                    let width = f64::from(width.clamp(epsilon, maximum) as f32);
                    widths[index] = width;
                    fixed += width;
                }
                ColumnPolicy::Flex { weight, min } => {
                    let weight = f64::from(weight.clamp(epsilon, maximum) as f32);
                    let floor = f64::from(min.clamp(epsilon, maximum) as f32);
                    widths[index] = floor;
                    flex.push((index, weight, floor));
                }
            }
        }
        let floor_total: f64 = flex.iter().map(|entry| entry.2).sum();
        let capacity = flex.len() as f64 * maximum;
        let target = (constraint - fixed).max(0.0).max(floor_total).min(capacity);
        if flex.is_empty() || target == floor_total {
            return widths;
        }
        let mut low = 0.0;
        let mut high = target.max(1.0);
        let mut bracketed = false;
        for _ in 0..512 {
            let total = flex
                .iter()
                .map(|(_, weight, floor)| (high * weight).clamp(*floor, maximum))
                .sum::<f64>();
            if total >= target {
                bracketed = true;
                break;
            }
            high *= 2.0;
        }
        assert!(bracketed, "dense oracle failed to bracket the flex target");
        for _ in 0..256 {
            let middle = (low + high) * 0.5;
            let total: f64 = flex
                .iter()
                .map(|(_, weight, floor)| (middle * weight).clamp(*floor, maximum))
                .sum();
            if total < target {
                low = middle;
            } else {
                high = middle;
            }
        }
        let lambda = high;
        for (index, weight, floor) in flex {
            widths[index] = (lambda * weight).clamp(floor, maximum);
        }
        widths
    }

    fn assert_layout_matches_dense(
        index: &ColumnIndex,
        policies: &[ColumnPolicy],
        constraint: f64,
    ) {
        let layout = index.solve(constraint).unwrap();
        let expected = naive_widths(policies, constraint);
        let expected_total: f64 = expected.iter().sum();
        assert!((layout.total_extent() - expected_total).abs() < 1e-7);
        for start in 0..=policies.len() {
            for end in start..=policies.len() {
                let range = AxisRange::from_u64(start as u64, end as u64).unwrap();
                let actual = layout.range_extent(range).unwrap();
                let wanted: f64 = expected[start..end].iter().sum();
                assert!(
                    (actual - wanted).abs() < 1e-7,
                    "range {start}..{end}: actual={actual} wanted={wanted}"
                );
            }
        }
    }

    #[test]
    fn weighted_water_fill_ranges_match_dense_oracle_and_zero_floors_are_additive() {
        let policies = vec![
            ColumnPolicy::Fixed { width: 10.0 },
            ColumnPolicy::Flex {
                weight: 1.0,
                min: 0.0,
            },
            ColumnPolicy::Flex {
                weight: 2.0,
                min: 5.0,
            },
            ColumnPolicy::Flex {
                weight: 7.0,
                min: 31.0,
            },
            ColumnPolicy::Fixed { width: 7.0 },
        ];
        let index = ColumnIndex::build(policies.clone()).unwrap();
        for constraint in [0.0, 17.0, 20.0, 100.0, 1_000.0] {
            assert_layout_matches_dense(&index, &policies, constraint);
        }

        let zero = index.solve(0.0).unwrap();
        let singleton = zero
            .range_extent(AxisRange::from_u64(1, 2).unwrap())
            .unwrap();
        assert_eq!(singleton, COLUMN_EXTENT_EPSILON);
        let doubled = ColumnIndex::build(vec![
            ColumnPolicy::Flex {
                weight: 1.0,
                min: 0.0,
            },
            ColumnPolicy::Flex {
                weight: 1.0,
                min: 0.0,
            },
        ])
        .unwrap()
        .solve(0.0)
        .unwrap()
        .total_extent();
        assert_eq!(doubled, COLUMN_EXTENT_EPSILON * 2.0);
    }

    #[test]
    fn representable_upper_cap_participates_in_water_fill_and_fixed_geometry() {
        let maximum = COLUMN_EXTENT_MAX;
        let policies = vec![
            ColumnPolicy::Flex {
                weight: 2.0,
                min: 0.0,
            },
            ColumnPolicy::Flex {
                weight: 1.0,
                min: 0.0,
            },
        ];
        let index = ColumnIndex::build(policies.clone()).unwrap();
        let layout = index.solve(1.8 * maximum).unwrap();
        let first = layout
            .range_extent(AxisRange::from_u64(0, 1).unwrap())
            .unwrap();
        let second = layout
            .range_extent(AxisRange::from_u64(1, 2).unwrap())
            .unwrap();
        assert_eq!(first, maximum);
        assert!((second / maximum - 0.8).abs() < 1e-12);
        assert!((layout.total_extent() / maximum - 1.8).abs() < 1e-12);

        let fixed = ColumnIndex::build(vec![ColumnPolicy::Fixed { width: f64::MAX }]).unwrap();
        assert_eq!(fixed.fixed_and_min_total(), maximum);
        assert_eq!(fixed.solve(0.0).unwrap().total_extent(), maximum);
    }

    #[test]
    fn capacity_subranges_keep_large_fixed_columns_and_are_additive() {
        let capacity = COLUMN_EXTENT_MAX;
        let policies = vec![
            ColumnPolicy::Fixed {
                width: capacity * 0.5,
            },
            ColumnPolicy::Flex {
                weight: 1.0,
                min: 1.0,
            },
            ColumnPolicy::Fixed {
                width: capacity * 0.25,
            },
            ColumnPolicy::Flex {
                weight: 2.0,
                min: 1.0,
            },
        ];
        let layout = ColumnIndex::build(policies)
            .unwrap()
            .solve(f64::MAX)
            .unwrap();
        let range = |start, end| {
            layout
                .range_extent(AxisRange::from_u64(start, end).unwrap())
                .unwrap()
        };

        assert_eq!(range(0, 2), capacity * 1.5);
        assert_eq!(range(1, 3), capacity * 1.25);
        assert_eq!(range(0, 2), range(0, 1) + range(1, 2));
        assert_eq!(range(1, 3), range(1, 2) + range(2, 3));
    }

    #[test]
    fn canonical_extremes_and_directed_breakpoints_stay_representable() {
        for (bound, weight) in [
            (COLUMN_EXTENT_EPSILON, COLUMN_EXTENT_EPSILON),
            (COLUMN_EXTENT_MAX, COLUMN_EXTENT_EPSILON),
            (COLUMN_EXTENT_EPSILON, COLUMN_EXTENT_MAX),
            (COLUMN_EXTENT_MAX, COLUMN_EXTENT_MAX),
            (0.3, 0.1),
            (17.0, 3.0),
        ] {
            let threshold = directed_threshold(bound, weight).unwrap();
            assert!(threshold * weight >= bound);
            assert!(next_down(threshold) * weight < bound);
        }

        let policies = vec![
            ColumnPolicy::Flex {
                weight: f64::MIN_POSITIVE,
                min: 0.0,
            },
            ColumnPolicy::Flex {
                weight: f64::MAX,
                min: f64::MAX,
            },
            ColumnPolicy::Fixed { width: f64::MAX },
        ];
        let index = ColumnIndex::build(policies).unwrap();
        assert_eq!(
            index.policy(SlotId::new(0)),
            Some(ColumnPolicy::Flex {
                weight: COLUMN_EXTENT_EPSILON,
                min: COLUMN_EXTENT_EPSILON,
            })
        );
        assert_eq!(
            index.policy(SlotId::new(1)),
            Some(ColumnPolicy::Flex {
                weight: COLUMN_EXTENT_MAX,
                min: COLUMN_EXTENT_MAX,
            })
        );
        assert_eq!(
            index.policy(SlotId::new(2)),
            Some(ColumnPolicy::Fixed {
                width: COLUMN_EXTENT_MAX,
            })
        );
        for constraint in [0.0, COLUMN_EXTENT_MAX * 2.5, f64::MAX] {
            let layout = index.solve(constraint).unwrap();
            assert!(layout.total_extent().is_finite());
            for column in 0..3 {
                let extent = layout
                    .range_extent(AxisRange::from_u64(column, column + 1).unwrap())
                    .unwrap();
                assert!(extent.is_finite());
                assert!((COLUMN_EXTENT_EPSILON..=COLUMN_EXTENT_MAX).contains(&extent));
            }
        }
    }

    #[test]
    fn decimal_and_extreme_policy_cycles_restore_geometry_bits() {
        let decimal = ColumnPolicy::Flex {
            weight: 0.1,
            min: 0.3,
        };
        let shared_breakpoint = ColumnPolicy::Flex {
            weight: 0.2,
            min: 0.6,
        };
        let extreme = ColumnPolicy::Flex {
            weight: f64::MAX,
            min: f64::MIN_POSITIVE,
        };
        let policies = vec![
            decimal,
            shared_breakpoint,
            ColumnPolicy::Fixed { width: 17.25 },
            shared_breakpoint,
        ];
        let mut index =
            ColumnIndex::build_with_catalog(policies, vec![decimal, shared_breakpoint, extreme])
                .unwrap();
        let slot = index.slot_at(TableIndex::ZERO).unwrap();
        let constraints = [1.0, 100.0, COLUMN_EXTENT_MAX * 1.5];
        let original_totals = (
            index.fixed_and_min_total().to_bits(),
            index.flex_weight_total().to_bits(),
        );
        let original_solutions: Vec<_> = constraints
            .iter()
            .map(|constraint| {
                let layout = index.solve(*constraint).unwrap();
                (
                    layout.total_extent().to_bits(),
                    layout
                        .range_extent(AxisRange::from_u64(0, 2).unwrap())
                        .unwrap()
                        .to_bits(),
                )
            })
            .collect();

        for _ in 0..2_000 {
            index = index.update_policy(slot, extreme).unwrap();
            index = index.update_policy(slot, decimal).unwrap();
        }

        assert_eq!(
            (
                index.fixed_and_min_total().to_bits(),
                index.flex_weight_total().to_bits(),
            ),
            original_totals
        );
        let restored_solutions: Vec<_> = constraints
            .iter()
            .map(|constraint| {
                let layout = index.solve(*constraint).unwrap();
                (
                    layout.total_extent().to_bits(),
                    layout
                        .range_extent(AxisRange::from_u64(0, 2).unwrap())
                        .unwrap()
                        .to_bits(),
                )
            })
            .collect();
        assert_eq!(restored_solutions, original_solutions);
    }

    #[test]
    fn empty_singleton_and_no_op_moves_are_exact() {
        let empty = ColumnIndex::build(Vec::new()).unwrap();
        assert_eq!(empty.count(), TableIndex::ZERO);
        assert_eq!(empty.solve(100.0).unwrap().total_extent(), 0.0);

        let singleton = ColumnIndex::build(vec![ColumnPolicy::Fixed { width: 12.0 }]).unwrap();
        let slot = singleton.slot_at(TableIndex::ZERO).unwrap();
        let self_move = singleton.move_before(slot, Some(slot)).unwrap();
        let append = singleton.move_before(slot, None).unwrap();
        assert_inverse(&self_move, &[slot]);
        assert_inverse(&append, &[slot]);
        assert_eq!(
            singleton
                .solve(0.0)
                .unwrap()
                .range_extent(AxisRange::from_u64(0, 1).unwrap())
                .unwrap(),
            12.0
        );
    }

    #[test]
    fn scale_and_long_history_keep_query_and_update_work_polylogarithmic() {
        let mut ten_thousand = ColumnIndex::build(mixed_policies(10_000)).unwrap();
        let hundred_thousand = ColumnIndex::build(mixed_policies(100_000)).unwrap();
        let ten_thousand_initial = ten_thousand.diagnostics();
        let hundred_thousand_initial = hundred_thousand.diagnostics();
        let ten_thousand_initial_storage = ten_thousand.storage_diagnostics();
        let hundred_thousand_initial_storage = hundred_thousand.storage_diagnostics();

        assert!(ten_thousand_initial.order_height <= 32);
        assert!(hundred_thousand_initial.order_height <= 40);
        assert!(ten_thousand_initial.policy_totals_height <= 32);
        assert!(hundred_thousand_initial.policy_totals_height <= 40);
        assert!(ten_thousand_initial.event_height <= 32);
        assert!(hundred_thousand_initial.event_height <= 32);
        assert!(ten_thousand_initial.max_event_identity_height <= 16);
        assert!(hundred_thousand_initial.max_event_identity_height <= 16);
        assert!(ten_thousand_initial.wavelet_levels <= 16);
        assert!(hundred_thousand_initial.wavelet_levels <= 16);
        assert!(ten_thousand_initial.max_wavelet_rope_height <= 32);
        assert!(hundred_thousand_initial.max_wavelet_rope_height <= 40);
        assert!(
            hundred_thousand_initial_storage.storage_nodes
                <= ten_thousand_initial_storage
                    .storage_nodes
                    .saturating_mul(20)
        );
        assert!(
            hundred_thousand_initial_storage.wavelet_stored_level_entries
                <= ten_thousand_initial_storage
                    .wavelet_stored_level_entries
                    .saturating_mul(20)
        );

        for index in [&ten_thousand, &hundred_thousand] {
            let layout = index.solve(1_000_000.0).unwrap_or_else(|error| {
                panic!("solve failed for {} columns: {error}", index.count().get())
            });
            assert!(layout.diagnostics().solve_nodes <= 256);
            let (_, work) = layout
                .range_extent_with_work(
                    AxisRange::new(
                        TableIndex::new(index.count().get() / 3),
                        TableIndex::new(index.count().get() * 2 / 3),
                    )
                    .unwrap(),
                )
                .unwrap();
            assert!(work <= 4_096, "range work was {work}");
        }

        let large_slot = hundred_thousand.slot_at(TableIndex::new(99_999)).unwrap();
        let hundred_thousand = hundred_thousand
            .update_policy(large_slot, ColumnPolicy::Fixed { width: 27.0 })
            .unwrap();
        assert!(hundred_thousand.diagnostics().last_rebuilt_order_nodes <= 8_192);

        let first = ten_thousand.slot_at(TableIndex::ZERO).unwrap();
        let mut dense: Vec<_> = (0..10_000_u64)
            .map(|position| {
                let slot = ten_thousand.slot_at(TableIndex::new(position)).unwrap();
                (slot, ten_thousand.policy(slot).unwrap())
            })
            .collect();
        for step in 0..2_000_u64 {
            let before = ten_thousand
                .slot_at(TableIndex::new((step * 37 + 1) % 10_000))
                .unwrap();
            ten_thousand = ten_thousand.move_before(first, Some(before)).unwrap();
            if before != first {
                let from = dense.iter().position(|entry| entry.0 == first).unwrap();
                let item = dense.remove(from);
                let target = dense.iter().position(|entry| entry.0 == before).unwrap();
                dense.insert(target, item);
            }
            assert!(ten_thousand.diagnostics().last_rebuilt_order_nodes <= 8_192);
            assert!(ten_thousand.diagnostics().order_height <= 32);
        }
        let after_history = ten_thousand.storage_diagnostics();
        assert!(
            after_history.storage_nodes
                <= ten_thousand_initial_storage.storage_nodes.saturating_mul(2),
            "current-root storage must not grow with discarded history"
        );
        assert!(
            after_history.wavelet_stored_level_entries
                <= ten_thousand_initial_storage
                    .wavelet_stored_level_entries
                    .saturating_mul(2)
        );
        ten_thousand.validate_invariants().unwrap();
        let layout = ten_thousand.solve(750_000.0).unwrap();
        let dense_policies: Vec<_> = dense.iter().map(|entry| entry.1).collect();
        let expected = naive_widths(&dense_policies, 750_000.0);
        let expected_total: f64 = expected.iter().sum();
        assert!((layout.total_extent() - expected_total).abs() < 1e-6);
        for (start, end) in [(0, 1), (1_000, 9_000), (9_999, 10_000)] {
            let actual = layout
                .range_extent(AxisRange::from_u64(start, end).unwrap())
                .unwrap();
            let wanted: f64 = expected[start as usize..end as usize].iter().sum();
            assert!((actual - wanted).abs() < 1e-6);
        }
        let (_, work) = layout
            .range_extent_with_work(AxisRange::from_u64(1_000, 9_000).unwrap())
            .unwrap();
        assert!(work <= 4_096);
        let moved_rank = ten_thousand.rank_of(first).unwrap();
        let singleton = layout
            .range_extent(AxisRange::new(moved_rank, moved_rank.checked_add(1).unwrap()).unwrap())
            .unwrap();
        assert!(singleton.is_finite() && singleton >= COLUMN_EXTENT_EPSILON);
    }
}
