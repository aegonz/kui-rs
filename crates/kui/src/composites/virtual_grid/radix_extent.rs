use std::sync::Arc;

use smallvec::SmallVec;

use super::logical::TableIndex;

const RADIX_BITS: u32 = 6;
const RADIX_MASK: u64 = (1 << RADIX_BITS) - 1;
const RADIX_LEVELS: u32 = u64::BITS.div_ceil(RADIX_BITS);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SparseExtentEntry {
    pub(crate) delta: f64,
    pub(crate) measured: bool,
}

impl SparseExtentEntry {
    pub(crate) const fn measured(delta: f64) -> Self {
        Self {
            delta,
            measured: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SparseRadix {
    root: Arc<RadixNode>,
}

#[derive(Clone, Debug, Default)]
struct RadixNode {
    delta_sum: f64,
    measured_count: u64,
    children: SmallVec<[(u8, Arc<RadixNode>); 4]>,
    entry: Option<SparseExtentEntry>,
}

impl SparseRadix {
    pub(crate) fn is_empty(&self) -> bool {
        self.root.entry.is_none() && self.root.children.is_empty()
    }

    pub(crate) fn with_entry(self, index: TableIndex, entry: SparseExtentEntry) -> Self {
        Self {
            root: insert(&self.root, index.get(), 0, entry),
        }
    }

    pub(crate) fn entry(&self, index: TableIndex) -> Option<SparseExtentEntry> {
        lookup(&self.root, index.get(), 0)
    }

    pub(crate) fn prefix_delta(&self, end_exclusive: TableIndex) -> f64 {
        prefix(&self.root, end_exclusive.get(), 0)
    }

    pub(crate) fn range_delta(&self, start: TableIndex, end_exclusive: TableIndex) -> f64 {
        self.range_delta_with_visits(start, end_exclusive).0
    }

    pub(crate) fn range_delta_with_visits(
        &self,
        start: TableIndex,
        end_exclusive: TableIndex,
    ) -> (f64, usize) {
        if end_exclusive <= start {
            return (0.0, 1);
        }
        range_sum_with_visits(
            &self.root,
            0,
            0,
            u128::from(start.get()),
            u128::from(end_exclusive.get()),
        )
    }

    #[cfg(test)]
    pub(crate) fn measured_count(&self) -> u64 {
        self.root.measured_count
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn node_count(&self) -> usize {
        count_nodes(&self.root)
    }
}

fn digit(index: u64, level: u32) -> u8 {
    let shift = (RADIX_LEVELS - level - 1) * RADIX_BITS;
    ((index >> shift) & RADIX_MASK) as u8
}

fn insert(
    node: &Arc<RadixNode>,
    index: u64,
    level: u32,
    entry: SparseExtentEntry,
) -> Arc<RadixNode> {
    let mut updated = node.as_ref().clone();
    if level == RADIX_LEVELS {
        updated.entry = Some(entry);
    } else {
        let child_digit = digit(index, level);
        match updated
            .children
            .binary_search_by_key(&child_digit, |(digit, _)| *digit)
        {
            Ok(position) => {
                updated.children[position].1 =
                    insert(&updated.children[position].1, index, level + 1, entry);
            }
            Err(position) => {
                let child = insert(&Arc::default(), index, level + 1, entry);
                updated.children.insert(position, (child_digit, child));
            }
        }
    }
    recompute(&mut updated);
    Arc::new(updated)
}

fn lookup(node: &RadixNode, index: u64, level: u32) -> Option<SparseExtentEntry> {
    if level == RADIX_LEVELS {
        return node.entry;
    }
    let child_digit = digit(index, level);
    let position = node
        .children
        .binary_search_by_key(&child_digit, |(digit, _)| *digit)
        .ok()?;
    lookup(&node.children[position].1, index, level + 1)
}

fn prefix(node: &RadixNode, end_exclusive: u64, level: u32) -> f64 {
    if level == RADIX_LEVELS {
        return 0.0;
    }
    let end_digit = digit(end_exclusive, level);
    let mut sum = 0.0;
    for (child_digit, child) in &node.children {
        match child_digit.cmp(&end_digit) {
            std::cmp::Ordering::Less => sum += child.delta_sum,
            std::cmp::Ordering::Equal => {
                sum += prefix(child, end_exclusive, level + 1);
                break;
            }
            std::cmp::Ordering::Greater => break,
        }
    }
    sum
}

fn range_sum_with_visits(
    node: &RadixNode,
    prefix_digits: u128,
    level: u32,
    start: u128,
    end_exclusive: u128,
) -> (f64, usize) {
    let remaining_bits = (RADIX_LEVELS - level) * RADIX_BITS;
    let subtree_start = prefix_digits << remaining_bits;
    let subtree_end = (prefix_digits + 1) << remaining_bits;
    if end_exclusive <= subtree_start || subtree_end <= start {
        return (0.0, 1);
    }
    if start <= subtree_start && subtree_end <= end_exclusive {
        return (node.delta_sum, 1);
    }
    if level == RADIX_LEVELS {
        return (node.entry.map_or(0.0, |entry| entry.delta), 1);
    }

    node.children
        .iter()
        .fold((0.0, 1), |(sum, visits), (digit, child)| {
            let child_prefix = (prefix_digits << RADIX_BITS) | u128::from(*digit);
            let (child_sum, child_visits) =
                range_sum_with_visits(child, child_prefix, level + 1, start, end_exclusive);
            (sum + child_sum, visits + child_visits)
        })
}

fn recompute(node: &mut RadixNode) {
    let own_delta = node.entry.map_or(0.0, |entry| entry.delta);
    let own_measured = u64::from(node.entry.is_some_and(|entry| entry.measured));
    node.delta_sum = own_delta
        + node
            .children
            .iter()
            .map(|(_, child)| child.delta_sum)
            .sum::<f64>();
    node.measured_count = own_measured
        + node
            .children
            .iter()
            .map(|(_, child)| child.measured_count)
            .sum::<u64>();
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
fn count_nodes(node: &RadixNode) -> usize {
    1 + node
        .children
        .iter()
        .map(|(_, child)| count_nodes(child))
        .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composites::virtual_grid::TableIndex;

    #[test]
    fn sparse_radix_prefix_matches_dense_oracle() {
        let mut tree = SparseRadix::default();
        let updates = [(3, 4.0), (65, -2.0), (4097, 8.5), (u32::MAX as u64, 1.0)];
        for (index, delta) in updates {
            tree = tree.with_entry(TableIndex::new(index), SparseExtentEntry::measured(delta));
        }
        for end in [0, 3, 4, 65, 66, 4097, 4098, u32::MAX as u64] {
            let expected: f64 = updates
                .iter()
                .filter(|(index, _)| *index < end)
                .map(|(_, delta)| *delta)
                .sum();
            assert_eq!(tree.prefix_delta(TableIndex::new(end)), expected);
        }
    }

    #[test]
    fn sparse_radix_path_copy_preserves_old_snapshot() {
        let first =
            SparseRadix::default().with_entry(TableIndex::new(9), SparseExtentEntry::measured(2.0));
        let second = first
            .clone()
            .with_entry(TableIndex::new(10), SparseExtentEntry::measured(3.0));
        assert_eq!(first.prefix_delta(TableIndex::new(11)), 2.0);
        assert_eq!(second.prefix_delta(TableIndex::new(11)), 5.0);
    }

    #[test]
    fn sparse_radix_node_count_depends_on_measurements_not_logical_count() {
        let small = SparseRadix::default()
            .with_entry(TableIndex::new(10), SparseExtentEntry::measured(1.0));
        let huge = SparseRadix::default().with_entry(
            TableIndex::new(u64::MAX - 1),
            SparseExtentEntry::measured(1.0),
        );
        assert_eq!(small.node_count(), huge.node_count());
    }

    #[test]
    fn sparse_radix_entry_replacement_preserves_count() {
        let first = SparseRadix::default()
            .with_entry(TableIndex::new(42), SparseExtentEntry::measured(3.0));
        let second = first
            .clone()
            .with_entry(TableIndex::new(42), SparseExtentEntry::measured(7.5));

        assert_eq!(first.entry(TableIndex::new(42)).unwrap().delta, 3.0);
        assert_eq!(second.entry(TableIndex::new(42)).unwrap().delta, 7.5);
        assert_eq!(second.measured_count(), 1);
    }

    #[test]
    fn sparse_radix_range_delta_spans_all_index_bits() {
        let mut tree = SparseRadix::default();
        for (index, delta) in [
            (1, 0.5),
            (63, 1.0),
            (64, 2.0),
            (1_u64 << 63, -4.0),
            (u64::MAX - 1, 8.0),
        ] {
            tree = tree.with_entry(TableIndex::new(index), SparseExtentEntry::measured(delta));
        }

        assert_eq!(
            tree.range_delta(TableIndex::new(63), TableIndex::new(65)),
            3.0
        );
        assert_eq!(
            tree.range_delta(TableIndex::new(1_u64 << 63), TableIndex::new(u64::MAX)),
            4.0
        );
        assert_eq!(
            tree.range_delta(TableIndex::new(65), TableIndex::new(65)),
            0.0
        );
    }

    #[test]
    fn sparse_radix_range_delta_does_not_cancel_unrelated_prefixes() {
        let tree = SparseRadix::default()
            .with_entry(TableIndex::ZERO, SparseExtentEntry::measured(1e30))
            .with_entry(TableIndex::new(100), SparseExtentEntry::measured(1.0));

        assert_eq!(
            tree.range_delta(TableIndex::new(100), TableIndex::new(101)),
            1.0
        );
    }

    #[test]
    fn sparse_radix_max_prefix_includes_max_minus_one_only() {
        let tree = SparseRadix::default()
            .with_entry(
                TableIndex::new(u64::MAX - 1),
                SparseExtentEntry::measured(2.0),
            )
            .with_entry(TableIndex::new(u64::MAX), SparseExtentEntry::measured(4.0));

        assert_eq!(tree.prefix_delta(TableIndex::new(u64::MAX)), 2.0);
        assert_eq!(
            tree.range_delta(TableIndex::new(u64::MAX - 1), TableIndex::new(u64::MAX)),
            2.0
        );
    }
}
