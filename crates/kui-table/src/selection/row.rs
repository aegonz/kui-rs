use kui::composites::{AxisRange, TableIndex};
use rustc_hash::FxHashSet;

use crate::TableKey;

/// A compact, normalized set of half-open logical index intervals.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IntervalSet {
    intervals: Vec<AxisRange>,
}

impl IntervalSet {
    /// Adds a range, coalescing every overlapping or adjacent interval.
    pub fn add(&mut self, range: AxisRange) {
        if range.is_empty() {
            return;
        }

        let mut start = range.start();
        let mut end = range.end_exclusive();
        let mut merged = Vec::with_capacity(self.intervals.len().saturating_add(1));
        let mut inserted = false;

        for current in self.intervals.drain(..) {
            if current.end_exclusive() < start {
                merged.push(current);
            } else if end < current.start() {
                if !inserted {
                    merged.push(AxisRange::new(start, end).expect("ordered interval"));
                    inserted = true;
                }
                merged.push(current);
            } else {
                start = start.min(current.start());
                end = end.max(current.end_exclusive());
            }
        }

        if !inserted {
            merged.push(AxisRange::new(start, end).expect("ordered interval"));
        }
        self.intervals = merged;
    }

    /// Removes a range, splitting stored intervals when necessary.
    pub fn remove(&mut self, range: AxisRange) {
        if range.is_empty() {
            return;
        }

        let mut remaining = Vec::with_capacity(self.intervals.len().saturating_add(1));
        for current in self.intervals.drain(..) {
            let Some(intersection) = current.intersection(range) else {
                remaining.push(current);
                continue;
            };
            if current.start() < intersection.start() {
                remaining.push(
                    AxisRange::new(current.start(), intersection.start())
                        .expect("non-empty left interval"),
                );
            }
            if intersection.end_exclusive() < current.end_exclusive() {
                remaining.push(
                    AxisRange::new(intersection.end_exclusive(), current.end_exclusive())
                        .expect("non-empty right interval"),
                );
            }
        }
        self.intervals = remaining;
    }

    /// Applies symmetric difference with a range.
    pub fn toggle(&mut self, range: AxisRange) {
        if range.is_empty() {
            return;
        }

        let mut uncovered = Vec::new();
        let mut cursor = range.start();
        for current in &self.intervals {
            if current.end_exclusive() <= cursor {
                continue;
            }
            if range.end_exclusive() <= current.start() {
                break;
            }
            if cursor < current.start() {
                uncovered.push(
                    AxisRange::new(cursor, current.start().min(range.end_exclusive()))
                        .expect("non-empty uncovered interval"),
                );
            }
            cursor = cursor.max(current.end_exclusive());
            if range.end_exclusive() <= cursor {
                break;
            }
        }
        if cursor < range.end_exclusive() {
            uncovered.push(
                AxisRange::new(cursor, range.end_exclusive())
                    .expect("non-empty uncovered interval"),
            );
        }

        self.remove(range);
        for fragment in uncovered {
            self.add(fragment);
        }
    }

    pub fn contains(&self, index: TableIndex) -> bool {
        let insertion = self
            .intervals
            .partition_point(|range| range.start() <= index);
        insertion != 0 && self.intervals[insertion - 1].contains(index)
    }

    pub fn clear(&mut self) {
        self.intervals.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.intervals.is_empty()
    }

    pub fn len(&self) -> usize {
        self.intervals.len()
    }

    pub fn intervals(&self) -> &[AxisRange] {
        &self.intervals
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct RevisionedIntervals {
    ordering_revision: u64,
    intervals: IntervalSet,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct AllExcept<RowKey: TableKey> {
    universe_revision: u64,
    excluded: FxHashSet<RowKey>,
}

/// Compact stable-key and revision-scoped row selection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowSelection<RowKey: TableKey> {
    explicit: FxHashSet<RowKey>,
    ranges: Option<RevisionedIntervals>,
    all_except: Option<AllExcept<RowKey>>,
}

impl<RowKey: TableKey> Default for RowSelection<RowKey> {
    fn default() -> Self {
        Self {
            explicit: FxHashSet::default(),
            ranges: None,
            all_except: None,
        }
    }
}

impl<RowKey: TableKey> RowSelection<RowKey> {
    pub fn select_key(&mut self, key: RowKey) {
        if let Some(all_except) = &mut self.all_except {
            all_except.excluded.remove(&key);
        } else {
            self.explicit.insert(key);
        }
    }

    pub fn toggle_key(&mut self, key: RowKey) {
        if let Some(all_except) = &mut self.all_except {
            if !all_except.excluded.remove(&key) {
                all_except.excluded.insert(key);
            }
        } else if !self.explicit.remove(&key) {
            self.explicit.insert(key);
        }
    }

    pub fn exclude_key(&mut self, key: RowKey) {
        if let Some(all_except) = &mut self.all_except {
            all_except.excluded.insert(key);
        } else {
            self.explicit.remove(&key);
        }
    }

    pub fn add_range(&mut self, ordering_revision: u64, range: AxisRange) {
        if range.is_empty() {
            return;
        }
        self.all_except = None;
        let revisioned = self.ranges.get_or_insert_with(|| RevisionedIntervals {
            ordering_revision,
            intervals: IntervalSet::default(),
        });
        if revisioned.ordering_revision != ordering_revision {
            revisioned.ordering_revision = ordering_revision;
            revisioned.intervals.clear();
        }
        revisioned.intervals.add(range);
    }

    pub fn remove_range(&mut self, ordering_revision: u64, range: AxisRange) {
        if range.is_empty() {
            return;
        }
        let Some(revisioned) = &mut self.ranges else {
            return;
        };
        if revisioned.ordering_revision != ordering_revision {
            self.ranges = None;
            return;
        }
        revisioned.intervals.remove(range);
        if revisioned.intervals.is_empty() {
            self.ranges = None;
        }
    }

    pub fn toggle_range(&mut self, ordering_revision: u64, range: AxisRange) {
        if range.is_empty() {
            return;
        }
        self.all_except = None;
        let revisioned = self.ranges.get_or_insert_with(|| RevisionedIntervals {
            ordering_revision,
            intervals: IntervalSet::default(),
        });
        if revisioned.ordering_revision != ordering_revision {
            revisioned.ordering_revision = ordering_revision;
            revisioned.intervals.clear();
        }
        revisioned.intervals.toggle(range);
        if revisioned.intervals.is_empty() {
            self.ranges = None;
        }
    }

    pub fn select_all(&mut self, universe_revision: u64) {
        self.explicit.clear();
        self.ranges = None;
        self.all_except = Some(AllExcept {
            universe_revision,
            excluded: FxHashSet::default(),
        });
    }

    pub fn contains_explicit(&self, key: &RowKey) -> bool {
        self.explicit.contains(key)
    }

    pub fn contains_key(&self, universe_revision: u64, key: &RowKey) -> bool {
        self.all_except.as_ref().is_some_and(|all_except| {
            all_except.universe_revision == universe_revision && !all_except.excluded.contains(key)
        }) || self.explicit.contains(key)
    }

    pub fn contains_index(&self, ordering_revision: u64, index: TableIndex) -> bool {
        self.ranges.as_ref().is_some_and(|revisioned| {
            revisioned.ordering_revision == ordering_revision
                && revisioned.intervals.contains(index)
        })
    }

    pub fn explicit_key_count(&self) -> usize {
        self.explicit.len()
    }

    pub fn interval_count(&self) -> usize {
        self.ranges
            .as_ref()
            .map_or(0, |revisioned| revisioned.intervals.len())
    }

    pub fn excluded_key_count(&self) -> usize {
        self.all_except
            .as_ref()
            .map_or(0, |all_except| all_except.excluded.len())
    }

    pub fn all_except_universe_revision(&self) -> Option<u64> {
        self.all_except
            .as_ref()
            .map(|all_except| all_except.universe_revision)
    }

    pub fn is_empty(&self) -> bool {
        self.explicit.is_empty() && self.ranges.is_none() && self.all_except.is_none()
    }

    pub fn clear(&mut self) {
        self.explicit.clear();
        self.ranges = None;
        self.all_except = None;
    }

    pub(crate) fn explicit_keys(&self) -> impl Iterator<Item = &RowKey> {
        self.explicit.iter()
    }

    pub(crate) fn intervals(&self) -> &[AxisRange] {
        self.ranges
            .as_ref()
            .map_or(&[], |revisioned| revisioned.intervals.intervals())
    }

    pub(crate) fn reconcile(&mut self, ordering_revision: u64, universe_revision: u64) {
        if self
            .ranges
            .as_ref()
            .is_some_and(|ranges| ranges.ordering_revision != ordering_revision)
        {
            self.ranges = None;
        }
        if self
            .all_except
            .as_ref()
            .is_some_and(|all_except| all_except.universe_revision != universe_revision)
        {
            self.all_except = None;
        }
    }
}
