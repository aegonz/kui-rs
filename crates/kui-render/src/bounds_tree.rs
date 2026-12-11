//! `BoundsTree`: the footprints of one container group's entries, in
//! painter's order, for "which earlier (or later) entries overlap this box"
//! queries.
//!
//! The tree is a segment tree over the entries in painter's order: leaf `i`
//! is entry `i`'s footprint, and each node holds the union of its two
//! children. A query walks down from the root, skipping a node whose union
//! misses the box or whose entries all lie outside the asked range of
//! positions. Painter's order is close to spatial order in a list or a grid
//! (neighbouring entries are drawn next to each other), so most nodes a
//! query reaches are near the asking entry. Leaves are updated in place
//! (O(log n)); entries are only added or removed by a rebuild, which is a
//! structural frame.
//!
//! Boxes are closed: two boxes that touch overlap. An empty box (x0 > x1)
//! overlaps nothing.

/// A box x0, y0, x1, y1.
pub(crate) type Bounds = [f32; 4];

/// The box that overlaps nothing and is the identity of a union.
pub(crate) const EMPTY: Bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];

/// Whether two closed boxes share a point.
#[inline]
pub(crate) fn overlaps(a: &Bounds, b: &Bounds) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

/// The smallest box holding both.
#[inline]
pub(crate) fn union(a: &Bounds, b: &Bounds) -> Bounds {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

/// Whether a box holds no point.
#[inline]
pub(crate) fn is_empty(a: &Bounds) -> bool {
    !(a[0] <= a[2] && a[1] <= a[3])
}

/// The deepest a query's stack goes: one entry per level of a tree of 2^31
/// leaves, plus slack.
const STACK: usize = 64;

/// A segment tree of boxes over entries in painter's order.
#[derive(Debug, Default)]
pub(crate) struct BoundsTree {
    /// `2 * size` nodes; node 1 is the root, leaf `i` is node `size + i`.
    nodes: Vec<Bounds>,
    /// Leaves: a power of two, at least `len`.
    size: usize,
    len: usize,
}

impl BoundsTree {
    /// Entries in the tree.
    #[cfg(test)]
    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// Rebuild over `boxes`, in order. Reuses the node buffer; it grows
    /// only past its largest size so far. Level by level, only the nodes
    /// over some entry are joined; the rest are empty.
    pub(crate) fn build(&mut self, boxes: impl ExactSizeIterator<Item = Bounds>) {
        self.len = boxes.len();
        self.size = self.len.next_power_of_two().max(1);
        self.nodes.resize(2 * self.size, EMPTY);
        let leaves = &mut self.nodes[self.size..];
        for (leaf, bounds) in leaves.iter_mut().zip(boxes) {
            *leaf = bounds;
        }
        leaves[self.len..].fill(EMPTY);
        let (mut level, mut used) = (self.size / 2, self.len);
        while level > 0 {
            used = used.div_ceil(2);
            for node in level..level + used {
                self.nodes[node] = union(&self.nodes[2 * node], &self.nodes[2 * node + 1]);
            }
            self.nodes[level + used..2 * level].fill(EMPTY);
            level /= 2;
        }
    }

    /// The nodes the buffer holds without growing. A build over `n` entries
    /// needs `2 * n.next_power_of_two()` nodes, so it allocates nothing
    /// when that is at most this.
    pub(crate) fn capacity(&self) -> usize {
        self.nodes.capacity()
    }

    /// The box of entry `at`.
    pub(crate) fn get(&self, at: usize) -> Bounds {
        self.nodes[self.size + at]
    }

    /// Set entry `at`'s box and the unions above it.
    pub(crate) fn set(&mut self, at: usize, bounds: Bounds) {
        debug_assert!(at < self.len, "{at} is past {}", self.len);
        let mut node = self.size + at;
        self.nodes[node] = bounds;
        while node > 1 {
            node /= 2;
            let joined = union(&self.nodes[2 * node], &self.nodes[2 * node + 1]);
            if self.nodes[node] == joined {
                break;
            }
            self.nodes[node] = joined;
        }
    }

    /// The union of every entry's box.
    pub(crate) fn total(&self) -> Bounds {
        self.nodes.get(1).copied().unwrap_or(EMPTY)
    }

    /// Call `visit` with each entry in `lo..hi` whose box overlaps
    /// `bounds`, in increasing order.
    pub(crate) fn query(
        &self,
        lo: usize,
        hi: usize,
        bounds: &Bounds,
        mut visit: impl FnMut(usize),
    ) {
        let hi = hi.min(self.len);
        if lo >= hi || is_empty(bounds) {
            return;
        }
        // (node, first leaf, leaves), right child pushed first so the left
        // is visited first.
        let mut stack = [(0usize, 0usize, 0usize); STACK];
        stack[0] = (1, 0, self.size);
        let mut depth = 1;
        while depth > 0 {
            depth -= 1;
            let (node, first, span) = stack[depth];
            if first >= hi || first + span <= lo || !overlaps(&self.nodes[node], bounds) {
                continue;
            }
            if span == 1 {
                visit(first);
                continue;
            }
            let half = span / 2;
            stack[depth] = (2 * node + 1, first + half, half);
            stack[depth + 1] = (2 * node, first, half);
            depth += 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxes(n: usize) -> Vec<Bounds> {
        // A grid of unit boxes, 7 per row, with some empty ones.
        (0..n)
            .map(|i| {
                if i % 11 == 10 {
                    return EMPTY;
                }
                let (x, y) = ((i % 7) as f32 * 1.5, (i / 7) as f32 * 1.5);
                [x, y, x + 1.0 + (i % 3) as f32, y + 1.0]
            })
            .collect()
    }

    fn brute(boxes: &[Bounds], lo: usize, hi: usize, query: &Bounds) -> Vec<usize> {
        (lo..hi.min(boxes.len()))
            .filter(|&i| overlaps(&boxes[i], query))
            .collect()
    }

    #[test]
    fn queries_match_a_scan_in_order() {
        for n in [0, 1, 2, 3, 64, 100, 257] {
            let mut list = boxes(n);
            let mut tree = BoundsTree::default();
            tree.build(list.iter().copied());
            assert_eq!(tree.len(), n);
            let queries = [
                [0.0, 0.0, 0.5, 0.5],
                [2.0, 3.0, 6.0, 4.0],
                [-5.0, -5.0, 100.0, 100.0],
                [1.0, 1.0, 1.0, 1.0],
                EMPTY,
            ];
            for query in &queries {
                for (lo, hi) in [(0, n), (n / 3, n), (0, n / 2), (n / 4, n / 4 + 5)] {
                    let mut seen = Vec::new();
                    tree.query(lo, hi, query, |i| seen.push(i));
                    assert_eq!(seen, brute(&list, lo, hi, query), "n={n} {lo}..{hi}");
                }
            }
            // Moved leaves update the unions above them.
            for i in (0..n).step_by(5) {
                list[i] = [50.0 + i as f32, 50.0, 51.0 + i as f32, 51.0];
                tree.set(i, list[i]);
            }
            let far = [49.0, 49.0, 400.0, 52.0];
            let mut seen = Vec::new();
            tree.query(0, n, &far, |i| seen.push(i));
            assert_eq!(seen, brute(&list, 0, n, &far));
            assert_eq!(tree.total(), list.iter().fold(EMPTY, |a, b| union(&a, b)));
        }
    }

    #[test]
    fn touching_boxes_overlap_and_empty_ones_never_do() {
        assert!(overlaps(&[0.0, 0.0, 1.0, 1.0], &[1.0, 1.0, 2.0, 2.0]));
        assert!(!overlaps(&[0.0, 0.0, 1.0, 1.0], &[1.01, 0.0, 2.0, 1.0]));
        assert!(!overlaps(&EMPTY, &[-1e30, -1e30, 1e30, 1e30]));
        assert!(is_empty(&EMPTY));
    }
}
