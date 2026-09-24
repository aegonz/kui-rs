use std::collections::VecDeque;
use std::sync::Arc;

use super::persistent::{PersistentHashMap, PersistentOrderedMap, hash_map, ordered_map};
#[cfg(test)]
use super::snapshot::ResolvedCellOwner;
use super::snapshot::{TileMemoryAccounting, TilePayload, tile_memory_accounting};
use super::{ProjectedColumns, TileCacheKey, TileCoordinate, TiledSourceConfig};
use crate::source::{DemandPriority, TableDataError, TableKey};

pub(super) struct CacheInsert<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    pub(super) inserted: bool,
    pub(super) evicted: Vec<Arc<TilePayload<CellInput, RowKey, ColumnKey>>>,
    pub(super) error: Option<TableDataError>,
}

struct CacheEntry<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    payload: Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
    accounting: TileMemoryAccounting,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> Clone
    for CacheEntry<CellInput, RowKey, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            payload: Arc::clone(&self.payload),
            accounting: self.accounting,
        }
    }
}

type AttemptMembership<ColumnKey> = PersistentOrderedMap<u64, TileCacheKey<ColumnKey>>;
type ReuseKey<ColumnKey> = (TileCoordinate, ProjectedColumns<ColumnKey>);
type AttemptPayload<CellInput, RowKey, ColumnKey> =
    (u64, Arc<TilePayload<CellInput, RowKey, ColumnKey>>);

#[derive(Clone, Copy)]
struct LruLink {
    previous: Option<u64>,
    next: Option<u64>,
}

pub(super) struct TileCache<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    entries: PersistentHashMap<TileCacheKey<ColumnKey>, CacheEntry<CellInput, RowKey, ColumnKey>>,
    attempt_keys: PersistentHashMap<u64, TileCacheKey<ColumnKey>>,
    row_origins: PersistentHashMap<(u64, u64), AttemptMembership<ColumnKey>>,
    reuse_origins: PersistentHashMap<ReuseKey<ColumnKey>, AttemptMembership<ColumnKey>>,
    lru: PersistentHashMap<u64, LruLink>,
    lru_head: Option<u64>,
    lru_tail: Option<u64>,
    reuse_origin_entries: usize,
    current_accounted_bytes: usize,
    current_declared_payload_bytes: usize,
    current_framework_structural_bytes: usize,
    max_accounted_bytes: usize,
    max_tiles: usize,
    revision: Arc<()>,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> Clone
    for TileCache<CellInput, RowKey, ColumnKey>
{
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            attempt_keys: self.attempt_keys.clone(),
            row_origins: self.row_origins.clone(),
            reuse_origins: self.reuse_origins.clone(),
            lru: self.lru.clone(),
            lru_head: self.lru_head,
            lru_tail: self.lru_tail,
            reuse_origin_entries: self.reuse_origin_entries,
            current_accounted_bytes: self.current_accounted_bytes,
            current_declared_payload_bytes: self.current_declared_payload_bytes,
            current_framework_structural_bytes: self.current_framework_structural_bytes,
            max_accounted_bytes: self.max_accounted_bytes,
            max_tiles: self.max_tiles,
            revision: Arc::clone(&self.revision),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum CacheInsertPhase {
    Preflight,
    Scan,
    Select,
    Apply,
    Insert,
    Complete,
}

pub(super) struct CacheInsertCursor<CellInput, RowKey: TableKey, ColumnKey: TableKey> {
    candidate: TileCache<CellInput, RowKey, ColumnKey>,
    base_revision: Arc<()>,
    payload: Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
    phase: CacheInsertPhase,
    incoming_retention: u8,
    replacing_attempt: Option<u64>,
    prospective_entries: usize,
    prospective_bytes: usize,
    accounting: Option<TileMemoryAccounting>,
    scan_next: Option<u64>,
    lower_candidates: [VecDeque<u64>; 4],
    equal_unpinned_candidates: VecDeque<u64>,
    equal_stale_candidates: VecDeque<u64>,
    select_rank: usize,
    selected: VecDeque<u64>,
    inserted: bool,
    evicted: Vec<Arc<TilePayload<CellInput, RowKey, ColumnKey>>>,
    error: Option<TableDataError>,
    #[cfg(test)]
    steps: usize,
    #[cfg(test)]
    applied_victims: usize,
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey> TileCache<CellInput, RowKey, ColumnKey> {
    pub(super) fn new(config: &TiledSourceConfig) -> Self {
        Self {
            entries: hash_map(),
            attempt_keys: hash_map(),
            row_origins: hash_map(),
            reuse_origins: hash_map(),
            lru: hash_map(),
            lru_head: None,
            lru_tail: None,
            reuse_origin_entries: 0,
            current_accounted_bytes: 0,
            current_declared_payload_bytes: 0,
            current_framework_structural_bytes: 0,
            max_accounted_bytes: config.max_accounted_bytes,
            max_tiles: config.max_tiles,
            revision: Arc::new(()),
        }
    }

    pub(super) fn get(
        &mut self,
        key: &TileCacheKey<ColumnKey>,
    ) -> Option<Arc<TilePayload<CellInput, RowKey, ColumnKey>>> {
        let payload = Arc::clone(&self.entries.get(key)?.payload);
        self.touch(key);
        Some(payload)
    }

    pub(super) fn get_stale_equivalent(
        &mut self,
        key: &TileCacheKey<ColumnKey>,
    ) -> Option<Arc<TilePayload<CellInput, RowKey, ColumnKey>>> {
        let stale_key = self.stale_origin_key(key)?;
        let payload = Arc::clone(&self.entries.get(&stale_key)?.payload);
        self.touch(&stale_key);
        Some(payload)
    }

    pub(super) fn stale_origin_key(
        &self,
        key: &TileCacheKey<ColumnKey>,
    ) -> Option<TileCacheKey<ColumnKey>> {
        let identity = (key.coordinate, key.columns.clone());
        let (_, stale_key) = self.reuse_origins.get(&identity)?.last()?;
        (stale_key.data_generation < key.data_generation && self.entries.get(stale_key).is_some())
            .then(|| stale_key.clone())
    }

    pub(super) fn payload_for_row_after(
        &self,
        data_generation: u64,
        row_tile: u64,
        after_attempt: Option<u64>,
    ) -> Option<AttemptPayload<CellInput, RowKey, ColumnKey>> {
        let members = self.row_origins.get(&(data_generation, row_tile))?;
        let (attempt, key) = if let Some(after) = after_attempt {
            use std::ops::Bound::{Excluded, Unbounded};
            members.range((Excluded(after), Unbounded)).next()?
        } else {
            members.first()?
        };
        let entry = self.entries.get(key)?;
        Some((*attempt, Arc::clone(&entry.payload)))
    }

    pub(super) fn begin_insert(
        &self,
        payload: Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
    ) -> CacheInsertCursor<CellInput, RowKey, ColumnKey> {
        CacheInsertCursor {
            candidate: self.clone(),
            base_revision: Arc::clone(&self.revision),
            payload,
            phase: CacheInsertPhase::Preflight,
            incoming_retention: 0,
            replacing_attempt: None,
            prospective_entries: 0,
            prospective_bytes: 0,
            accounting: None,
            scan_next: None,
            lower_candidates: std::array::from_fn(|_| VecDeque::new()),
            equal_unpinned_candidates: VecDeque::new(),
            equal_stale_candidates: VecDeque::new(),
            select_rank: 0,
            selected: VecDeque::new(),
            inserted: false,
            evicted: Vec::new(),
            error: None,
            #[cfg(test)]
            steps: 0,
            #[cfg(test)]
            applied_victims: 0,
        }
    }

    #[cfg(test)]
    fn insert(
        &mut self,
        payload: Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
        priority_for: impl Fn(&TileCacheKey<ColumnKey>) -> Option<DemandPriority>,
    ) -> CacheInsert<CellInput, RowKey, ColumnKey> {
        let mut cursor = self.begin_insert(payload);
        while !cursor.advance(&priority_for) {}
        cursor
            .install(self)
            .expect("synchronous cache insertion retains its cache revision")
    }

    pub(super) fn current_accounted_bytes(&self) -> usize {
        self.current_accounted_bytes
    }

    pub(super) fn current_declared_payload_bytes(&self) -> usize {
        self.current_declared_payload_bytes
    }

    pub(super) fn current_framework_structural_bytes(&self) -> usize {
        self.current_framework_structural_bytes
    }

    pub(super) fn len(&self) -> usize {
        self.entries.size()
    }

    pub(super) fn contains(&self, key: &TileCacheKey<ColumnKey>) -> bool {
        self.entries.get(key).is_some()
    }

    pub(super) fn reuse_origin_count(&self) -> usize {
        self.reuse_origin_entries
    }

    fn touch(&mut self, key: &TileCacheKey<ColumnKey>) {
        let Some(entry) = self.entries.get(key) else {
            return;
        };
        let attempt = entry.payload.attempt_generation;
        if self.lru_tail == Some(attempt) {
            return;
        }
        self.remove_lru(attempt);
        self.append_lru(attempt);
        self.note_mutation();
    }

    fn append_lru(&mut self, attempt: u64) {
        let previous = self.lru_tail;
        self.lru.insert_mut(
            attempt,
            LruLink {
                previous,
                next: None,
            },
        );
        if let Some(previous) = previous {
            self.lru
                .get_mut(&previous)
                .expect("LRU tail remains linked")
                .next = Some(attempt);
        } else {
            self.lru_head = Some(attempt);
        }
        self.lru_tail = Some(attempt);
    }

    fn remove_lru(&mut self, attempt: u64) {
        let Some(link) = self.lru.get(&attempt).copied() else {
            return;
        };
        if let Some(previous) = link.previous {
            self.lru
                .get_mut(&previous)
                .expect("LRU previous link remains present")
                .next = link.next;
        } else {
            self.lru_head = link.next;
        }
        if let Some(next) = link.next {
            self.lru
                .get_mut(&next)
                .expect("LRU next link remains present")
                .previous = link.previous;
        } else {
            self.lru_tail = link.previous;
        }
        self.lru.remove_mut(&attempt);
    }

    fn insert_payload(
        &mut self,
        payload: Arc<TilePayload<CellInput, RowKey, ColumnKey>>,
    ) -> Result<(), TableDataError> {
        if self.entries.get(&payload.key).is_some() {
            self.remove_key(&payload.key);
        }
        let attempt = payload.attempt_generation;
        if attempt == 0 {
            return Err(TableDataError::invalid(
                "cached payload attempt id must be nonzero",
            ));
        }
        if self.attempt_keys.get(&attempt).is_some() {
            return Err(TableDataError::invalid(
                "cached payload attempt id collides with an existing cache entry",
            ));
        }
        let accounting = tile_memory_accounting(
            payload.row_keys.len(),
            payload.columns.len(),
            payload.declared_payload_bytes,
        )?;
        self.current_accounted_bytes = self
            .current_accounted_bytes
            .checked_add(accounting.accounted_bytes)
            .expect("validated cache insertion fits byte accounting");
        self.current_declared_payload_bytes = self
            .current_declared_payload_bytes
            .checked_add(accounting.declared_payload_bytes)
            .expect("validated cache payload bytes fit accounting");
        self.current_framework_structural_bytes = self
            .current_framework_structural_bytes
            .checked_add(accounting.framework_structural_bytes)
            .expect("validated cache structural bytes fit accounting");
        self.attempt_keys.insert_mut(attempt, payload.key.clone());
        self.add_membership(&payload);
        self.append_lru(attempt);
        self.entries.insert_mut(
            payload.key.clone(),
            CacheEntry {
                payload,
                accounting,
            },
        );
        self.note_mutation();
        debug_assert!(self.current_accounted_bytes <= self.max_accounted_bytes);
        debug_assert!(self.entries.size() <= self.max_tiles);
        Ok(())
    }

    fn add_membership(&mut self, payload: &Arc<TilePayload<CellInput, RowKey, ColumnKey>>) {
        let attempt = payload.attempt_generation;
        let row_identity = (payload.key.data_generation, payload.key.coordinate.row_tile);
        if self.row_origins.get(&row_identity).is_none() {
            self.row_origins.insert_mut(row_identity, ordered_map());
        }
        self.row_origins
            .get_mut(&row_identity)
            .expect("row-origin membership was initialized")
            .insert_mut(attempt, payload.key.clone());

        let reuse_identity = (payload.key.coordinate, payload.key.columns.clone());
        if self.reuse_origins.get(&reuse_identity).is_none() {
            self.reuse_origins
                .insert_mut(reuse_identity.clone(), ordered_map());
        }
        self.reuse_origins
            .get_mut(&reuse_identity)
            .expect("reuse-origin membership was initialized")
            .insert_mut(attempt, payload.key.clone());
        self.reuse_origin_entries = self
            .reuse_origin_entries
            .checked_add(1)
            .expect("cache reuse-origin membership count cannot overflow");
    }

    fn remove_key(
        &mut self,
        key: &TileCacheKey<ColumnKey>,
    ) -> Option<Arc<TilePayload<CellInput, RowKey, ColumnKey>>> {
        let entry = self.entries.get(key)?.clone();
        let payload = entry.payload;
        let accounting = entry.accounting;
        let attempt = payload.attempt_generation;
        self.entries.remove_mut(key);
        self.attempt_keys.remove_mut(&attempt);
        self.remove_lru(attempt);
        self.current_accounted_bytes = self
            .current_accounted_bytes
            .checked_sub(accounting.accounted_bytes)
            .expect("cache removal byte accounting cannot underflow");
        self.current_declared_payload_bytes = self
            .current_declared_payload_bytes
            .checked_sub(accounting.declared_payload_bytes)
            .expect("cache payload byte accounting cannot underflow");
        self.current_framework_structural_bytes = self
            .current_framework_structural_bytes
            .checked_sub(accounting.framework_structural_bytes)
            .expect("cache structural byte accounting cannot underflow");

        let row_identity = (payload.key.data_generation, payload.key.coordinate.row_tile);
        let remove_row = if let Some(members) = self.row_origins.get_mut(&row_identity) {
            members.remove_mut(&attempt);
            members.is_empty()
        } else {
            false
        };
        if remove_row {
            self.row_origins.remove_mut(&row_identity);
        }

        let reuse_identity = (payload.key.coordinate, payload.key.columns.clone());
        let remove_reuse = if let Some(members) = self.reuse_origins.get_mut(&reuse_identity) {
            members.remove_mut(&attempt);
            members.is_empty()
        } else {
            false
        };
        if remove_reuse {
            self.reuse_origins.remove_mut(&reuse_identity);
        }
        self.reuse_origin_entries = self
            .reuse_origin_entries
            .checked_sub(1)
            .expect("cache reuse-origin membership count cannot underflow");
        self.note_mutation();
        Some(payload)
    }

    fn note_mutation(&mut self) {
        self.revision = Arc::new(());
    }
}

impl<CellInput, RowKey: TableKey, ColumnKey: TableKey>
    CacheInsertCursor<CellInput, RowKey, ColumnKey>
{
    /// Advance one bounded admission operation.
    ///
    /// A scan step visits one LRU entry, a selection step chooses at most one
    /// victim, and an apply step removes at most one victim from the private
    /// persistent cache candidate. The live cache is untouched until install.
    /// The explicit phases keep cache admission transactional and debit one
    /// scan, selection, eviction, or insertion unit per call.
    #[allow(clippy::too_many_lines)]
    pub(super) fn advance(
        &mut self,
        priority_for: &impl Fn(&TileCacheKey<ColumnKey>) -> Option<DemandPriority>,
    ) -> bool {
        #[cfg(test)]
        {
            self.steps += 1;
        }
        match self.phase {
            CacheInsertPhase::Preflight => {
                if self.payload.attempt_generation == 0 {
                    self.error = Some(TableDataError::invalid(
                        "cached payload attempt id must be nonzero",
                    ));
                    self.phase = CacheInsertPhase::Complete;
                    return true;
                }
                if self
                    .candidate
                    .attempt_keys
                    .get(&self.payload.attempt_generation)
                    .is_some()
                {
                    self.error = Some(TableDataError::invalid(
                        "cached payload attempt id collides with an existing cache entry",
                    ));
                    self.phase = CacheInsertPhase::Complete;
                    return true;
                }
                let accounting = match tile_memory_accounting(
                    self.payload.row_keys.len(),
                    self.payload.columns.len(),
                    self.payload.declared_payload_bytes,
                ) {
                    Ok(accounting) => accounting,
                    Err(error) => {
                        self.error = Some(error);
                        self.phase = CacheInsertPhase::Complete;
                        return true;
                    }
                };
                if accounting.accounted_bytes > self.candidate.max_accounted_bytes {
                    self.phase = CacheInsertPhase::Complete;
                    return true;
                }
                self.accounting = Some(accounting);
                self.incoming_retention = retention_priority(priority_for(&self.payload.key));
                self.replacing_attempt = self
                    .candidate
                    .entries
                    .get(&self.payload.key)
                    .map(|entry| entry.payload.attempt_generation);
                let replaced_bytes = self
                    .candidate
                    .entries
                    .get(&self.payload.key)
                    .map_or(0, |entry| entry.accounting.accounted_bytes);
                self.prospective_entries = self
                    .candidate
                    .entries
                    .size()
                    .checked_sub(usize::from(self.replacing_attempt.is_some()))
                    .expect("cache replacement count cannot underflow");
                self.prospective_bytes = self
                    .candidate
                    .current_accounted_bytes
                    .checked_sub(replaced_bytes)
                    .expect("cache replacement bytes cannot underflow");
                self.phase = if self.is_over_budget() {
                    self.scan_next = self.candidate.lru_head;
                    CacheInsertPhase::Scan
                } else {
                    CacheInsertPhase::Insert
                };
            }
            CacheInsertPhase::Scan => {
                let Some(attempt) = self.scan_next else {
                    self.phase = CacheInsertPhase::Select;
                    return false;
                };
                self.scan_next = self
                    .candidate
                    .lru
                    .get(&attempt)
                    .expect("LRU scan attempt has a link")
                    .next;
                if self.replacing_attempt == Some(attempt) {
                    return false;
                }
                let key = self
                    .candidate
                    .attempt_keys
                    .get(&attempt)
                    .expect("LRU attempt points at an exact cache key");
                let retention = retention_priority(priority_for(key));
                if retention < self.incoming_retention {
                    self.lower_candidates[retention as usize].push_back(attempt);
                } else if retention == self.incoming_retention {
                    if retention == 0 {
                        self.equal_unpinned_candidates.push_back(attempt);
                    } else if is_stale_origin_for(key, &self.payload.key) {
                        self.equal_stale_candidates.push_back(attempt);
                    }
                }
            }
            CacheInsertPhase::Select => {
                if !self.is_over_budget() {
                    self.phase = CacheInsertPhase::Apply;
                    return false;
                }
                if self.select_rank < self.incoming_retention as usize {
                    if let Some(attempt) = self.lower_candidates[self.select_rank].pop_front() {
                        self.select_victim(attempt);
                    } else {
                        self.select_rank += 1;
                    }
                    return false;
                }
                let equal_candidate = if self.incoming_retention == 0 {
                    self.equal_unpinned_candidates.pop_front()
                } else {
                    self.equal_stale_candidates.pop_front()
                };
                if let Some(attempt) = equal_candidate {
                    self.select_victim(attempt);
                } else {
                    self.phase = CacheInsertPhase::Complete;
                    return true;
                }
            }
            CacheInsertPhase::Apply => {
                if let Some(attempt) = self.selected.pop_front() {
                    let key = self
                        .candidate
                        .attempt_keys
                        .get(&attempt)
                        .expect("selected cache victim remains present")
                        .clone();
                    let removed = self
                        .candidate
                        .remove_key(&key)
                        .expect("selected cache victim removes exactly once");
                    self.evicted.push(removed);
                    #[cfg(test)]
                    {
                        self.applied_victims += 1;
                    }
                } else {
                    self.phase = CacheInsertPhase::Insert;
                }
            }
            CacheInsertPhase::Insert => {
                match self.candidate.insert_payload(Arc::clone(&self.payload)) {
                    Ok(()) => self.inserted = true,
                    Err(error) => self.error = Some(error),
                }
                self.phase = CacheInsertPhase::Complete;
                return true;
            }
            CacheInsertPhase::Complete => return true,
        }
        false
    }

    pub(super) fn install(
        self,
        target: &mut TileCache<CellInput, RowKey, ColumnKey>,
    ) -> Option<CacheInsert<CellInput, RowKey, ColumnKey>> {
        if !Arc::ptr_eq(&target.revision, &self.base_revision) {
            return None;
        }
        if self.inserted {
            *target = self.candidate;
        }
        Some(CacheInsert {
            inserted: self.inserted,
            evicted: self.evicted,
            error: self.error,
        })
    }

    fn select_victim(&mut self, attempt: u64) {
        let key = self
            .candidate
            .attempt_keys
            .get(&attempt)
            .expect("admission candidate attempt has an exact key");
        let bytes = self
            .candidate
            .entries
            .get(key)
            .expect("admission candidate key remains in cache")
            .accounting
            .accounted_bytes;
        self.prospective_entries = self
            .prospective_entries
            .checked_sub(1)
            .expect("planned cache eviction count cannot underflow");
        self.prospective_bytes = self
            .prospective_bytes
            .checked_sub(bytes)
            .expect("planned cache eviction bytes cannot underflow");
        self.selected.push_back(attempt);
    }

    fn is_over_budget(&self) -> bool {
        self.prospective_entries
            .checked_add(1)
            .is_none_or(|count| count > self.candidate.max_tiles)
            || self
                .prospective_bytes
                .checked_add(
                    self.accounting
                        .expect("cache admission preflight computed accounting")
                        .accounted_bytes,
                )
                .is_none_or(|bytes| bytes > self.candidate.max_accounted_bytes)
    }

    #[cfg(test)]
    fn steps_for_test(&self) -> usize {
        self.steps
    }

    #[cfg(test)]
    fn applied_victims_for_test(&self) -> usize {
        self.applied_victims
    }
}

const fn retention_priority(priority: Option<DemandPriority>) -> u8 {
    match priority {
        None => 0,
        Some(DemandPriority::Predicted) => 1,
        Some(DemandPriority::Overscan) => 2,
        Some(DemandPriority::Visible) => 3,
    }
}

fn is_stale_origin_for<ColumnKey: TableKey>(
    candidate: &TileCacheKey<ColumnKey>,
    incoming: &TileCacheKey<ColumnKey>,
) -> bool {
    candidate.data_generation < incoming.data_generation
        && candidate.coordinate == incoming.coordinate
        && candidate.columns == incoming.columns
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::TableLoadState;
    use kui::composites::{AxisRange, TableIndex};
    use std::num::NonZeroUsize;

    fn payload(row_tile: u64, declared_payload_bytes: usize) -> Arc<TilePayload<String, u64, u64>> {
        payload_with_generation(row_tile, 1, row_tile + 1, declared_payload_bytes)
    }

    fn payload_with_generation(
        row_tile: u64,
        data_generation: u64,
        attempt_generation: u64,
        declared_payload_bytes: usize,
    ) -> Arc<TilePayload<String, u64, u64>> {
        Arc::new(TilePayload {
            key: TileCacheKey {
                data_generation,
                coordinate: TileCoordinate::new(row_tile, 0),
                columns: Arc::<[(TableIndex, u64)]>::from([(TableIndex::ZERO, 10)]).into(),
            },
            attempt_generation,
            rows: AxisRange::from_u64(row_tile, row_tile + 1).unwrap(),
            row_keys: Arc::from([TableLoadState::Ready(row_tile)]),
            columns: Arc::from([10]),
            cells: Arc::from([TableLoadState::Ready(row_tile.to_string())]),
            declared_payload_bytes,
        })
    }

    fn shaped_payload(
        rows: usize,
        columns: usize,
        declared_payload_bytes: usize,
    ) -> Arc<TilePayload<String, u64, u64>> {
        Arc::new(TilePayload {
            key: TileCacheKey {
                data_generation: 1,
                coordinate: TileCoordinate::new(0, 0),
                columns: Arc::<[(TableIndex, u64)]>::from(
                    (0..columns)
                        .map(|column| (TableIndex::new(column as u64), 10 + column as u64))
                        .collect::<Vec<_>>(),
                )
                .into(),
            },
            attempt_generation: 1,
            rows: AxisRange::from_u64(0, rows as u64).unwrap(),
            row_keys: (0..rows)
                .map(|row| TableLoadState::Ready(row as u64))
                .collect::<Vec<_>>()
                .into(),
            columns: (0..columns)
                .map(|column| 10 + column as u64)
                .collect::<Vec<_>>()
                .into(),
            cells: (0..rows * columns)
                .map(|cell| TableLoadState::Ready(cell.to_string()))
                .collect::<Vec<_>>()
                .into(),
            declared_payload_bytes,
        })
    }

    fn accounted(declared_payload_bytes: usize) -> usize {
        tile_memory_accounting(1, 1, declared_payload_bytes)
            .unwrap()
            .accounted_bytes
    }

    fn budget(declared_payloads: &[usize]) -> usize {
        declared_payloads
            .iter()
            .map(|declared| accounted(*declared))
            .sum()
    }

    #[test]
    fn compact_index_accounting_is_exact_checked_and_authorizes_candidate_scratch() {
        let payload = shaped_payload(2, 3, 5);
        let accounting = tile_memory_accounting(2, 3, 5).unwrap();
        let live_structural = 2 * std::mem::size_of::<Option<NonZeroUsize>>()
            + 2 * 3 * std::mem::size_of::<Option<NonZeroUsize>>()
            + std::mem::size_of::<Arc<()>>()
            + 3 * std::mem::size_of::<ResolvedCellOwner>();
        assert_eq!(accounting.declared_payload_bytes, 5);
        assert_eq!(accounting.framework_structural_bytes, live_structural * 2);
        assert_eq!(
            accounting.accounted_bytes,
            accounting.declared_payload_bytes + accounting.framework_structural_bytes
        );

        let mut below = TileCache::new(&TiledSourceConfig {
            max_accounted_bytes: accounting.accounted_bytes - 1,
            max_tiles: 1,
            ..TiledSourceConfig::default()
        });
        let rejected = below.insert(Arc::clone(&payload), |_| None);
        assert!(!rejected.inserted);
        assert!(rejected.error.is_none());
        assert_eq!(below.current_accounted_bytes(), 0);

        let mut exact = TileCache::new(&TiledSourceConfig {
            max_accounted_bytes: accounting.accounted_bytes,
            max_tiles: 1,
            ..TiledSourceConfig::default()
        });
        assert!(exact.insert(payload, |_| None).inserted);
        assert_eq!(
            exact.current_declared_payload_bytes(),
            accounting.declared_payload_bytes
        );
        assert_eq!(
            exact.current_framework_structural_bytes(),
            accounting.framework_structural_bytes
        );
        assert_eq!(exact.current_accounted_bytes(), accounting.accounted_bytes);

        assert!(tile_memory_accounting(usize::MAX, usize::MAX, 1).is_err());
    }

    #[test]
    fn rejected_insertion_does_not_partially_evict_cache() {
        let config = TiledSourceConfig {
            max_accounted_bytes: budget(&[1, 1]),
            max_tiles: 2,
            ..TiledSourceConfig::default()
        };
        let mut cache = TileCache::new(&config);
        let low = payload(0, 1);
        let high = payload(1, 1);
        let incoming = payload(2, 2);
        assert!(cache.insert(Arc::clone(&low), |_| None).inserted);
        assert!(
            cache
                .insert(Arc::clone(&high), |key| {
                    (key == &high.key).then_some(DemandPriority::Overscan)
                })
                .inserted
        );

        let before_head = cache.lru_head;
        let before_tail = cache.lru_tail;
        let before_reuse = cache.reuse_origin_entries;
        let before_rows = cache.row_origins.size();
        let result = cache.insert(incoming, |key| {
            if key == &high.key {
                Some(DemandPriority::Overscan)
            } else if key.coordinate.row_tile == 2 {
                Some(DemandPriority::Predicted)
            } else {
                None
            }
        });

        assert!(!result.inserted);
        assert!(result.evicted.is_empty());
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.current_accounted_bytes(), budget(&[1, 1]));
        assert_eq!(cache.lru_head, before_head);
        assert_eq!(cache.lru_tail, before_tail);
        assert_eq!(cache.reuse_origin_entries, before_reuse);
        assert_eq!(cache.row_origins.size(), before_rows);
        assert!(cache.contains(&low.key));
        assert!(cache.contains(&high.key));
    }

    #[test]
    fn multi_victim_admission_scans_and_applies_at_most_one_entry_per_step() {
        let config = TiledSourceConfig {
            max_accounted_bytes: budget(&[1, 1, 1]),
            max_tiles: 3,
            ..TiledSourceConfig::default()
        };
        let mut cache = TileCache::new(&config);
        for row in 0..3 {
            assert!(cache.insert(payload(row, 1), |_| None).inserted);
        }
        let mut cursor = cache.begin_insert(payload(3, 3));
        while {
            let before = cursor.applied_victims_for_test();
            let complete = cursor.advance(&|key| {
                (key.coordinate.row_tile == 3).then_some(DemandPriority::Predicted)
            });
            assert!(cursor.applied_victims_for_test() - before <= 1);
            !complete
        } {
            assert_eq!(cache.len(), 3, "the live cache stays atomic until install");
            assert!(
                cursor.applied_victims_for_test() <= cursor.steps_for_test(),
                "one cursor step cannot apply more than one victim"
            );
        }
        assert_eq!(
            cache.len(),
            3,
            "completed private plan is still uninstalled"
        );
        let result = cursor.install(&mut cache).unwrap();
        assert!(result.inserted);
        assert_eq!(result.evicted.len(), 2);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.current_accounted_bytes(), accounted(3) + accounted(1));
    }

    #[test]
    fn equal_rank_non_stale_candidate_does_not_block_exact_stale_replacement() {
        let config = TiledSourceConfig {
            max_accounted_bytes: budget(&[1, 1]),
            max_tiles: 2,
            ..TiledSourceConfig::default()
        };
        let mut cache = TileCache::new(&config);
        let unrelated = payload_with_generation(1, 1, 1, 1);
        let stale = payload_with_generation(0, 1, 2, 1);
        let refresh = payload_with_generation(0, 2, 3, 1);
        assert!(
            cache
                .insert(Arc::clone(&unrelated), |_| {
                    Some(DemandPriority::Predicted)
                })
                .inserted
        );
        assert!(
            cache
                .insert(Arc::clone(&stale), |_| Some(DemandPriority::Predicted))
                .inserted
        );

        let insertion = cache.insert(refresh, |_| Some(DemandPriority::Predicted));
        assert!(insertion.inserted);
        assert_eq!(insertion.evicted.len(), 1);
        assert!(Arc::ptr_eq(&insertion.evicted[0], &stale));
        assert!(cache.contains(&unrelated.key));
        assert!(!cache.contains(&stale.key));
    }

    #[test]
    fn equal_unpinned_candidates_evict_in_exact_lru_order() {
        let config = TiledSourceConfig {
            max_accounted_bytes: budget(&[1, 1]),
            max_tiles: 2,
            ..TiledSourceConfig::default()
        };
        let mut cache = TileCache::new(&config);
        let first = payload_with_generation(0, 1, 1, 1);
        let second = payload_with_generation(1, 1, 2, 1);
        let incoming = payload_with_generation(2, 1, 3, 1);
        assert!(cache.insert(Arc::clone(&first), |_| None).inserted);
        assert!(cache.insert(Arc::clone(&second), |_| None).inserted);

        assert!(cache.get(&first.key).is_some(), "touch makes A the MRU");
        let insertion = cache.insert(Arc::clone(&incoming), |_| None);

        assert!(insertion.inserted);
        assert_eq!(insertion.evicted.len(), 1);
        assert!(Arc::ptr_eq(&insertion.evicted[0], &second));
        assert!(cache.contains(&first.key));
        assert!(cache.contains(&incoming.key));
        assert!(!cache.contains(&second.key));
    }

    #[test]
    fn exact_replacement_updates_attempt_memberships_and_bytes_once() {
        let config = TiledSourceConfig {
            max_accounted_bytes: budget(&[2, 2]),
            max_tiles: 2,
            ..TiledSourceConfig::default()
        };
        let mut cache = TileCache::new(&config);
        let original = payload_with_generation(0, 1, 1, 1);
        let replacement = payload_with_generation(0, 1, 2, 2);
        assert!(cache.insert(original, |_| None).inserted);
        let insertion = cache.insert(Arc::clone(&replacement), |_| None);
        assert!(insertion.inserted);
        assert!(insertion.error.is_none());
        assert!(insertion.evicted.is_empty());
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.current_accounted_bytes(), accounted(2));
        assert_eq!(cache.reuse_origin_count(), 1);
        assert!(cache.attempt_keys.get(&1).is_none());
        assert_eq!(cache.attempt_keys.get(&2), Some(&replacement.key));
        assert_eq!(cache.row_origins.get(&(1, 0)).unwrap().size(), 1);
        assert_eq!(cache.lru_head, Some(2));
        assert_eq!(cache.lru_tail, Some(2));
    }

    #[test]
    fn attempt_collision_fails_closed_without_corrupting_indexes() {
        let config = TiledSourceConfig {
            max_accounted_bytes: budget(&[2, 2]),
            max_tiles: 2,
            ..TiledSourceConfig::default()
        };
        let mut cache = TileCache::new(&config);
        let original = payload_with_generation(0, 1, 7, 1);
        let collision = payload_with_generation(1, 1, 7, 1);
        assert!(cache.insert(Arc::clone(&original), |_| None).inserted);
        let insertion = cache.insert(collision, |_| None);
        assert!(!insertion.inserted);
        assert!(insertion.error.is_some());
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.current_accounted_bytes(), accounted(1));
        assert_eq!(cache.reuse_origin_count(), 1);
        assert_eq!(cache.attempt_keys.get(&7), Some(&original.key));
        assert_eq!(cache.lru_head, Some(7));
        assert_eq!(cache.lru_tail, Some(7));
    }

    #[test]
    fn cursor_install_rejects_an_interleaved_live_cache_touch() {
        let config = TiledSourceConfig {
            max_accounted_bytes: budget(&[1, 1, 1]),
            max_tiles: 3,
            ..TiledSourceConfig::default()
        };
        let mut cache = TileCache::new(&config);
        let first = payload_with_generation(0, 1, 1, 1);
        let second = payload_with_generation(1, 1, 2, 1);
        assert!(cache.insert(Arc::clone(&first), |_| None).inserted);
        assert!(cache.insert(second, |_| None).inserted);
        let mut cursor = cache.begin_insert(payload_with_generation(2, 1, 3, 1));
        assert!(!cursor.advance(&|_| None));
        assert!(cache.get(&first.key).is_some());
        while !cursor.advance(&|_| None) {}
        assert!(cursor.install(&mut cache).is_none());
        assert_eq!(cache.len(), 2);
        assert!(!cache.contains(&TileCacheKey {
            data_generation: 1,
            coordinate: TileCoordinate::new(2, 0),
            columns: Arc::<[(TableIndex, u64)]>::from([(TableIndex::ZERO, 10)]).into(),
        }));
    }
}
