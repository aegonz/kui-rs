//! Draw lists: the painter list cut into one order list per layer and
//! kind, and the draws that read them.
//!
//! Within an epoch (the runs between two effect barriers) the draws go
//! layer by layer, and within a layer kind by kind ([`DRAWN`]'s order).
//! Each (layer, kind) bucket is one list of record indices in painter's
//! order, drawn by one `vs_ordered` draw. A **direct unit** (one segment's
//! consecutive runs of one kind and layer whose records lie back to back,
//! at least `direct_min` of them) is drawn by `vs_direct` at its block
//! instead, and splits its bucket's list where it falls: the entries before
//! it, the unit, the entries after it. The lists are built in two passes
//! over the painter list (the units and each bucket's count, then the
//! scatter; a third counts the sub-lists when there are units), into a
//! scratch list sized once at the order ring's region.
//!
//! The per-run list ([`Lists::per_run`]) draws every run directly in
//! painter's order: the test-only reference renderer, and (merging runs
//! whose records follow each other) the fallback when the order lists do
//! not fit a ring region that can grow no more.

use crate::kinds::DRAWN;
use crate::store::{BARRIER, PRun};

const S: usize = DRAWN.len();

/// One step of the encode: a draw, or an effect barrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Item {
    /// The kind's slot in [`DRAWN`], or [`BARRIER`].
    pub(crate) slot: u8,
    /// Reads the order list (`first` is a position in it), else the kind's
    /// slab directly (`first` is a record).
    pub(crate) ordered: bool,
    pub(crate) first: u32,
    pub(crate) count: u32,
}

impl Item {
    const BARRIER: Self = Self {
        slot: BARRIER,
        ordered: false,
        first: 0,
        count: 0,
    };
}

/// A direct unit.
#[derive(Debug, Clone, Copy)]
struct Unit {
    bucket: u32,
    /// Its first painter entry, and one past its last.
    start: u32,
    end: u32,
    /// Its records.
    first: u32,
    count: u32,
    /// Its place among its bucket's units.
    rank: u32,
}

/// The order list and the draws, rebuilt when the painter list's
/// structure, addresses or layers change.
#[derive(Debug, Default)]
pub(crate) struct Lists {
    /// Record indices, list by list.
    pub(crate) order: Vec<u32>,
    pub(crate) items: Vec<Item>,
    /// Per epoch: its first bucket.
    epoch_base: Vec<u32>,
    /// Direct units in painter's order, and their indices by bucket.
    units: Vec<Unit>,
    by_bucket: Vec<u32>,
    /// Per bucket: its first sub-list and its units.
    sub_base: Vec<u32>,
    unit_count: Vec<u32>,
    /// Per bucket, while scanning: units passed.
    passed: Vec<u32>,
    /// Per sub-list: instances, then its next position while scattering,
    /// and one past its last.
    counts: Vec<u32>,
    offsets: Vec<u32>,
    ends: Vec<u32>,
}

/// What a walk over the painter list reads: the direct units, each epoch's
/// first bucket and each bucket's first sub-list; and per bucket, the units
/// passed so far.
struct Walk<'a> {
    units: &'a [Unit],
    epoch_base: &'a [u32],
    sub_base: &'a [u32],
    passed: &'a mut Vec<u32>,
}

/// The bucket of layer `layer`, kind `slot`, in the epoch whose first
/// bucket is `base`.
const fn bucket(base: u32, layer: u32, slot: u8) -> u32 {
    base + layer * S as u32 + slot as u32
}

impl Lists {
    /// Instances the order list holds.
    pub(crate) fn ordered_instances(&self) -> u32 {
        self.order.len() as u32
    }

    /// Build the order lists and draws from the painter list, its runs'
    /// absolute layers and each epoch's highest layer. When the lists would
    /// pass `capacity` instances nothing is built, and the error holds the
    /// instances they need.
    pub(crate) fn build(
        &mut self,
        painter: &[PRun],
        layer: &[u32],
        max_layer: &[u32],
        direct_min: u32,
        capacity: u32,
    ) -> Result<(), u64> {
        // Buckets: per epoch, layers × kinds.
        self.epoch_base.clear();
        let mut buckets = 0u32;
        for &top in max_layer {
            self.epoch_base.push(buckets);
            buckets += (top + 1) * S as u32;
        }
        let buckets = buckets as usize;
        let ordered = self.units_and_counts(painter, layer, direct_min, buckets);
        if ordered > u64::from(capacity) {
            return Err(ordered);
        }
        self.sub_lists(painter, layer, buckets);
        let total = self.scatter(painter, layer);
        self.draws(max_layer, total);
        Ok(())
    }

    /// The first pass: the direct units, in painter's order, and each
    /// bucket's ordered instances; the instances the order lists need.
    fn units_and_counts(
        &mut self,
        painter: &[PRun],
        layer: &[u32],
        direct_min: u32,
        buckets: usize,
    ) -> u64 {
        self.units.clear();
        self.counts.clear();
        self.counts.resize(buckets, 0);
        let (epoch_base, units, counts) = (&self.epoch_base, &mut self.units, &mut self.counts);
        // The bucket being counted and its tally, kept in hand while the
        // painter list stays in it.
        let (mut current, mut tally) = (usize::MAX, 0u32);
        let mut epoch = 0usize;
        let mut at = 0usize;
        let mut ordered = 0u64;
        while at < painter.len() {
            let entry = painter[at];
            if entry.slot == BARRIER {
                epoch += 1;
                at += 1;
                continue;
            }
            let mut end = at + 1;
            let mut count = entry.count;
            if entry.count > 0 {
                while let Some(next) = painter.get(end) {
                    if next.seg != entry.seg
                        || next.slot != entry.slot
                        || next.count == 0
                        || layer[end] != layer[at]
                        || next.first != entry.first + count
                    {
                        break;
                    }
                    count += next.count;
                    end += 1;
                }
            }
            let home = bucket(epoch_base[epoch], layer[at], entry.slot);
            if count >= direct_min && count > 0 {
                units.push(Unit {
                    bucket: home,
                    start: at as u32,
                    end: end as u32,
                    first: entry.first,
                    count,
                    rank: 0,
                });
            } else {
                if home as usize != current {
                    if let Some(counted) = counts.get_mut(current) {
                        *counted += tally;
                    }
                    (current, tally) = (home as usize, 0);
                }
                tally += count;
                ordered += u64::from(count);
            }
            at = end;
        }
        if let Some(counted) = counts.get_mut(current) {
            *counted += tally;
        }
        ordered
    }

    /// Each bucket's units in order, and its sub-lists: one more than its
    /// units, counted in a second pass. Without units the sub-lists are the
    /// buckets, already counted.
    fn sub_lists(&mut self, painter: &[PRun], layer: &[u32], buckets: usize) {
        self.by_bucket.clear();
        self.unit_count.clear();
        self.unit_count.resize(buckets, 0);
        self.sub_base.clear();
        if self.units.is_empty() {
            self.sub_base.extend(0..buckets as u32);
        } else {
            self.by_bucket.extend(0..self.units.len() as u32);
            let units = &self.units;
            self.by_bucket
                .sort_unstable_by_key(|&u| (units[u as usize].bucket, units[u as usize].start));
            for &u in &self.by_bucket {
                let unit = &mut self.units[u as usize];
                unit.rank = self.unit_count[unit.bucket as usize];
                self.unit_count[unit.bucket as usize] += 1;
            }
            let mut subs = 0u32;
            for &count in &self.unit_count {
                self.sub_base.push(subs);
                subs += count + 1;
            }
            self.counts.clear();
            self.counts.resize(subs as usize, 0);
            let walk = Walk {
                units: &self.units,
                epoch_base: &self.epoch_base,
                sub_base: &self.sub_base,
                passed: &mut self.passed,
            };
            let counts = &mut self.counts;
            Self::scan(walk, painter, layer, |sub, entry| {
                counts[sub] += entry.count
            });
        }
    }

    /// Each sub-list's place, then the ordered entries' records scattered
    /// into the order list; the instances it holds.
    fn scatter(&mut self, painter: &[PRun], layer: &[u32]) -> u32 {
        self.offsets.clear();
        self.ends.clear();
        let mut total = 0u32;
        for &count in &self.counts {
            self.offsets.push(total);
            total += count;
            self.ends.push(total);
        }
        self.order.clear();
        self.order.resize(total as usize, 0);
        let walk = Walk {
            units: &self.units,
            epoch_base: &self.epoch_base,
            sub_base: &self.sub_base,
            passed: &mut self.passed,
        };
        let (order, offsets, ends) = (&mut self.order, &mut self.offsets, &self.ends);
        // The sub-list being written, its next place and its end, kept in
        // hand while the painter list stays in it.
        let (mut current, mut at, mut end) = (usize::MAX, 0usize, 0usize);
        Self::scan(walk, painter, layer, |sub, entry| {
            if sub != current {
                if let Some(next) = offsets.get_mut(current) {
                    *next = at as u32;
                }
                (current, at, end) = (sub, offsets[sub] as usize, ends[sub] as usize);
            }
            let count = entry.count as usize;
            if count <= 4 && at + 4 <= end {
                // Four at once, with no branch on the count: the places
                // past it are the sub-list's next entries', written again
                // when those come.
                let first = entry.first;
                order[at..at + 4].copy_from_slice(&[
                    first,
                    first.wrapping_add(1),
                    first.wrapping_add(2),
                    first.wrapping_add(3),
                ]);
            } else {
                for (slot, record) in order[at..at + count].iter_mut().zip(entry.first..) {
                    *slot = record;
                }
            }
            at += count;
        });
        total
    }

    /// The draws: per epoch, per bucket, its sub-lists and units in turn,
    /// a barrier between epochs.
    fn draws(&mut self, max_layer: &[u32], total: u32) {
        self.items.clear();
        let mut position = 0u32;
        let mut unit_at = 0usize;
        for (epoch, &top) in max_layer.iter().enumerate() {
            if epoch > 0 {
                self.items.push(Item::BARRIER);
            }
            for layer in 0..=top {
                for slot in 0..S as u8 {
                    let bucket = bucket(self.epoch_base[epoch], layer, slot) as usize;
                    let base = self.sub_base[bucket] as usize;
                    for rank in 0..=self.unit_count[bucket] as usize {
                        let count = self.counts[base + rank];
                        if count > 0 {
                            self.items.push(Item {
                                slot,
                                ordered: true,
                                first: position,
                                count,
                            });
                            position += count;
                        }
                        if rank < self.unit_count[bucket] as usize {
                            let unit = self.units[self.by_bucket[unit_at] as usize];
                            unit_at += 1;
                            self.items.push(Item {
                                slot,
                                ordered: false,
                                first: unit.first,
                                count: unit.count,
                            });
                        }
                    }
                }
            }
        }
        debug_assert_eq!(position, total);
    }

    /// Call `visit` with each ordered entry of the painter list and its
    /// sub-list, skipping the direct units. It borrows only the fields the
    /// walk reads, so `visit` may write the others and the walk keeps its
    /// own in hand.
    fn scan(
        Walk {
            units,
            epoch_base,
            sub_base,
            passed,
        }: Walk<'_>,
        painter: &[PRun],
        layer: &[u32],
        mut visit: impl FnMut(usize, &PRun),
    ) {
        passed.clear();
        passed.resize(sub_base.len(), 0);
        let mut epoch = 0usize;
        let mut next_unit = 0usize;
        let mut at = 0usize;
        while at < painter.len() {
            let entry = &painter[at];
            if entry.slot == BARRIER {
                epoch += 1;
                at += 1;
                continue;
            }
            if let Some(unit) = units.get(next_unit)
                && unit.start as usize == at
            {
                passed[unit.bucket as usize] += 1;
                next_unit += 1;
                at = unit.end as usize;
                continue;
            }
            if entry.count > 0 {
                let bucket = bucket(epoch_base[epoch], layer[at], entry.slot) as usize;
                let sub = if units.is_empty() {
                    bucket
                } else {
                    (sub_base[bucket] + passed[bucket]) as usize
                };
                visit(sub, entry);
            }
            at += 1;
        }
    }

    /// One direct draw per run in painter's order, a barrier for each
    /// barrier; with `merge`, a run whose records follow the last draw's
    /// of the same kind joins it. Nothing goes in the order list.
    pub(crate) fn per_run(&mut self, painter: &[PRun], merge: bool) {
        self.order.clear();
        self.items.clear();
        for entry in painter {
            if entry.slot == BARRIER {
                self.items.push(Item::BARRIER);
                continue;
            }
            if entry.count == 0 {
                continue;
            }
            if merge
                && let Some(last) = self.items.last_mut()
                && last.slot == entry.slot
                && !last.ordered
                && last.first + last.count == entry.first
            {
                last.count += entry.count;
                continue;
            }
            self.items.push(Item {
                slot: entry.slot,
                ordered: false,
                first: entry.first,
                count: entry.count,
            });
        }
    }

    /// Reserve the order list at a ring region's `capacity` instances, so
    /// it never grows on the frame path.
    pub(crate) fn reserve(&mut self, capacity: u32) {
        self.order.reserve(capacity as usize);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(seg: u32, slot: u8, first: u32, count: u32) -> PRun {
        PRun {
            first,
            count,
            run: 0,
            seg,
            slot,
        }
    }

    #[test]
    fn lists_go_by_layer_then_kind_in_painter_order() {
        // Two segments: a quad (0), lines (1), a quad (0); layers 0, 1, 2.
        let painter = [
            run(0, 0, 10, 1),
            run(0, 1, 50, 4),
            run(0, 0, 11, 1),
            run(1, 0, 20, 1),
            run(1, 1, 60, 4),
            run(1, 0, 21, 1),
        ];
        let layer = [0, 1, 2, 0, 1, 2];
        let mut lists = Lists::default();
        assert_eq!(lists.build(&painter, &layer, &[2], 4096, 1 << 10), Ok(()));
        assert_eq!(
            lists.order,
            [10, 20, 50, 51, 52, 53, 60, 61, 62, 63, 11, 21],
            "layer 0 quads, layer 1 lines, layer 2 quads"
        );
        let draws: Vec<_> = lists
            .items
            .iter()
            .map(|i| (i.slot, i.ordered, i.first, i.count))
            .collect();
        assert_eq!(draws, [(0, true, 0, 2), (1, true, 2, 8), (0, true, 10, 2)]);
        assert_eq!(lists.ordered_instances(), 12);
    }

    #[test]
    fn a_big_unit_draws_direct_and_splits_its_list() {
        // Segment 1's two quad runs are contiguous: 3 + 2 = 5 >= 4.
        let painter = [
            run(0, 0, 100, 1),
            run(1, 0, 7, 3),
            run(1, 0, 10, 2),
            run(2, 0, 200, 1),
        ];
        let mut lists = Lists::default();
        assert_eq!(lists.build(&painter, &[0; 4], &[0], 4, 1 << 10), Ok(()));
        assert_eq!(lists.order, [100, 200]);
        let draws: Vec<_> = lists
            .items
            .iter()
            .map(|i| (i.slot, i.ordered, i.first, i.count))
            .collect();
        assert_eq!(draws, [(0, true, 0, 1), (0, false, 7, 5), (0, true, 1, 1)]);
        // Not contiguous: no unit.
        let painter = [run(1, 0, 7, 3), run(1, 0, 11, 2)];
        assert_eq!(lists.build(&painter, &[0; 2], &[0], 4, 1 << 10), Ok(()));
        assert_eq!(lists.items.len(), 1);
        assert!(lists.items[0].ordered);
    }

    #[test]
    fn scattered_lists_equal_each_buckets_runs_in_painter_order() {
        // Runs of 1 to 6 records over two kinds and three layers in two
        // epochs, and one unit: drawn in turn, the draws give each epoch's
        // layers, each layer's kinds and each bucket's runs in painter's
        // order, whatever width the scatter wrote them at.
        let (mut painter, mut layer) = (Vec::new(), Vec::new());
        let (mut state, mut next) = (7u32, 1000u32);
        for seg in 0..400u32 {
            if seg == 200 {
                painter.push(PRun {
                    slot: BARRIER,
                    ..PRun::default()
                });
                layer.push(0);
                continue;
            }
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let count = (state >> 16) % 6 + 1;
            painter.push(run(seg, ((state >> 8) % 2) as u8, next, count));
            layer.push((state >> 4) % 3);
            next += count + 3;
        }
        painter.insert(50, run(9999, 0, 50_000, 8));
        layer.insert(50, 1);
        let mut lists = Lists::default();
        assert_eq!(lists.build(&painter, &layer, &[2, 2], 8, 1 << 12), Ok(()));
        assert_eq!(lists.units.len(), 1, "the 8-record run is a unit");
        let mut drawn = Vec::new();
        for item in &lists.items {
            match (item.slot, item.ordered) {
                (BARRIER, _) => drawn.push(u32::MAX),
                (_, true) => drawn.extend_from_slice(
                    &lists.order[item.first as usize..(item.first + item.count) as usize],
                ),
                (_, false) => drawn.extend(item.first..item.first + item.count),
            }
        }
        let barrier = painter.iter().position(|run| run.slot == BARRIER).unwrap();
        let mut wanted = Vec::new();
        for (epoch, range) in [0..barrier, barrier + 1..painter.len()]
            .into_iter()
            .enumerate()
        {
            if epoch > 0 {
                wanted.push(u32::MAX);
            }
            for at_layer in 0..3 {
                for slot in 0..2u8 {
                    for at in range.clone() {
                        let run = painter[at];
                        if layer[at] == at_layer && run.slot == slot {
                            wanted.extend(run.first..run.first + run.count);
                        }
                    }
                }
            }
        }
        assert_eq!(drawn, wanted);
    }

    #[test]
    fn barriers_split_epochs_and_overflow_builds_nothing() {
        let painter = [
            run(0, 1, 5, 2),
            PRun {
                slot: BARRIER,
                ..PRun::default()
            },
            run(1, 0, 9, 1),
        ];
        let mut lists = Lists::default();
        assert_eq!(lists.build(&painter, &[0, 0, 0], &[0, 0], 4096, 3), Ok(()));
        let draws: Vec<_> = lists
            .items
            .iter()
            .map(|i| (i.slot, i.ordered, i.first, i.count))
            .collect();
        assert_eq!(
            draws,
            [(1, true, 0, 2), (BARRIER, false, 0, 0), (0, true, 2, 1)]
        );
        assert_eq!(
            lists.build(&painter, &[0, 0, 0], &[0, 0], 4096, 2),
            Err(3),
            "3 instances past 2"
        );
        lists.per_run(&painter, true);
        let draws: Vec<_> = lists
            .items
            .iter()
            .map(|i| (i.slot, i.ordered, i.first, i.count))
            .collect();
        assert_eq!(
            draws,
            [(1, false, 5, 2), (BARRIER, false, 0, 0), (0, false, 9, 1)]
        );
    }
}
