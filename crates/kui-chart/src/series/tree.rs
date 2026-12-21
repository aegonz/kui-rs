//! The min/max index tree: each node covers 16 children and holds the
//! index of the lowest and of the highest value under it.
//!
//! One million points take 66,669 nodes of 8 B. An append writes one node
//! a level, five at that size. Finding a stretch's lowest and highest
//! reads the points at its two unaligned ends and whole nodes between them.

/// Points from which a series keeps a tree; under it, a stretch is scanned.
pub(crate) const TREE_MIN: usize = 4_096;

/// Children a node covers.
const FAN: usize = 16;

/// No value: a node whose points are all missing.
pub(crate) const NONE: u32 = u32::MAX;

/// A point's index, which the series keeps below [`NONE`].
fn index(i: usize) -> u32 {
    u32::try_from(i).unwrap_or(NONE)
}

/// The index of the lower value, the earlier on a tie; `NONE` loses.
fn lower(ys: &[f64], a: u32, b: u32) -> u32 {
    match (a, b) {
        (NONE, _) => b,
        (_, NONE) => a,
        _ => {
            let (va, vb) = (ys[a as usize], ys[b as usize]);
            if vb < va || (vb == va && b < a) { b } else { a }
        }
    }
}

/// The index of the higher value, the earlier on a tie; `NONE` loses.
fn higher(ys: &[f64], a: u32, b: u32) -> u32 {
    match (a, b) {
        (NONE, _) => b,
        (_, NONE) => a,
        _ => {
            let (va, vb) = (ys[a as usize], ys[b as usize]);
            if vb > va || (vb == va && b < a) { b } else { a }
        }
    }
}

/// Two `[lowest, highest]` pairs as one.
fn merge(ys: &[f64], a: [u32; 2], b: [u32; 2]) -> [u32; 2] {
    [lower(ys, a[0], b[0]), higher(ys, a[1], b[1])]
}

/// Point `i` as a pair: itself twice, or `NONE` when its value is missing.
fn point(ys: &[f64], i: usize) -> [u32; 2] {
    if ys[i].is_nan() {
        [NONE; 2]
    } else {
        [index(i); 2]
    }
}

/// The node count of each level over `points` points, bottom first.
fn shape(points: usize) -> impl Iterator<Item = usize> {
    std::iter::successors(Some(points.div_ceil(FAN)), |&size| {
        (size > 1).then(|| size.div_ceil(FAN))
    })
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Tree {
    /// `levels[0]` holds one node a 16 points, `levels[l]` one a 16 nodes
    /// of `l - 1`. Levels past `depth` are spare room from a reserve or a
    /// cleared series.
    levels: Vec<Vec<[u32; 2]>>,
    /// Levels in use; the top one has a single node. 0: not built.
    depth: usize,
}

impl Tree {
    pub(crate) const fn new() -> Self {
        Self {
            levels: Vec::new(),
            depth: 0,
        }
    }

    pub(crate) const fn is_built(&self) -> bool {
        self.depth > 0
    }

    /// Its nodes.
    pub(crate) fn nodes(&self) -> usize {
        self.levels[..self.depth].iter().map(Vec::len).sum()
    }

    /// Room for a tree over `points` points, so that building it and
    /// appending up to that count allocate nothing.
    pub(crate) fn reserve(&mut self, points: usize) {
        if points < TREE_MIN {
            return;
        }
        for (l, size) in shape(points).enumerate() {
            if l == self.levels.len() {
                self.levels.push(Vec::with_capacity(size));
            } else {
                let level = &mut self.levels[l];
                level.reserve(size.saturating_sub(level.len()));
            }
        }
    }

    /// Empties it, keeping its room.
    pub(crate) fn clear(&mut self) {
        for level in &mut self.levels {
            level.clear();
        }
        self.depth = 0;
    }

    /// Builds it over every point. Returns the nodes written.
    pub(crate) fn build(&mut self, ys: &[f64]) -> usize {
        self.clear();
        if ys.is_empty() {
            return 0;
        }
        let mut below = ys.len();
        for l in 0.. {
            let size = below.div_ceil(FAN);
            if l == self.levels.len() {
                self.levels.push(Vec::with_capacity(size));
            }
            let (done, rest) = self.levels.split_at_mut(l);
            let level = &mut rest[0];
            for node in 0..size {
                let children = node * FAN..((node + 1) * FAN).min(below);
                let pair = match done.last() {
                    None => children.fold([NONE; 2], |acc, i| merge(ys, acc, point(ys, i))),
                    Some(down) => down[children]
                        .iter()
                        .fold([NONE; 2], |acc, &child| merge(ys, acc, child)),
                };
                level.push(pair);
            }
            self.depth = l + 1;
            if size == 1 {
                break;
            }
            below = size;
        }
        self.nodes()
    }

    /// Takes in the last point of `ys`, appended after the tree was built.
    /// Returns the nodes written: one a level, and one more when the top
    /// splits.
    pub(crate) fn push(&mut self, ys: &[f64]) -> usize {
        let Some(i) = ys.len().checked_sub(1) else {
            return 0;
        };
        let mut pair = point(ys, i);
        let mut child = i;
        let mut written = 0;
        for l in 0..self.depth {
            let node = child / FAN;
            let level = &mut self.levels[l];
            if node == level.len() {
                level.push(pair);
            } else {
                level[node] = merge(ys, level[node], pair);
            }
            written += 1;
            pair = level[node];
            child = node;
        }
        // The top had one node and now has two: a new top over both.
        let top = self.depth - 1;
        if self.levels[top].len() == 2 {
            let over = merge(ys, self.levels[top][0], self.levels[top][1]);
            if self.levels.len() == self.depth {
                self.levels.push(Vec::with_capacity(1));
            }
            self.levels[self.depth].push(over);
            self.depth += 1;
            written += 1;
        }
        written
    }

    /// Takes in a new value of the last point of `ys`: works each node on
    /// its way up out again from its children, as the old value may have
    /// been a node's lowest or highest. Returns the nodes written, one a
    /// level.
    pub(crate) fn set_last(&mut self, ys: &[f64]) -> usize {
        let Some(last) = ys.len().checked_sub(1) else {
            return 0;
        };
        let mut child = last;
        for l in 0..self.depth {
            let node = child / FAN;
            // The last node of its level: its children run to the last one.
            let children = node * FAN..child + 1;
            let (done, rest) = self.levels.split_at_mut(l);
            rest[0][node] = match done.last() {
                None => children.fold([NONE; 2], |acc, i| merge(ys, acc, point(ys, i))),
                Some(down) => {
                    (down[children].iter()).fold([NONE; 2], |acc, &child| merge(ys, acc, child))
                }
            };
            child = node;
        }
        self.depth
    }

    /// The indices of the lowest and highest values in points `lo..hi`
    /// (`NONE` when all are missing), the earlier on a tie. `reads` counts
    /// the points and nodes read.
    pub(crate) fn extremes(&self, ys: &[f64], lo: usize, hi: usize, reads: &mut u64) -> [u32; 2] {
        let mut best = [NONE; 2];
        let (mut lo, mut hi) = (lo, hi.min(ys.len()));
        // Points at the unaligned ends.
        while lo < hi && lo % FAN != 0 {
            best = merge(ys, best, point(ys, lo));
            lo += 1;
            *reads += 1;
        }
        while lo < hi && hi % FAN != 0 {
            hi -= 1;
            best = merge(ys, best, point(ys, hi));
            *reads += 1;
        }
        for (l, level) in self.levels[..self.depth].iter().enumerate() {
            if lo >= hi {
                break;
            }
            // Whole nodes of this level, `lo..hi` in its units.
            lo /= FAN;
            hi /= FAN;
            if l + 1 == self.depth {
                for &pair in &level[lo..hi] {
                    best = merge(ys, best, pair);
                    *reads += 1;
                }
                break;
            }
            while lo < hi && lo % FAN != 0 {
                best = merge(ys, best, level[lo]);
                lo += 1;
                *reads += 1;
            }
            while lo < hi && hi % FAN != 0 {
                hi -= 1;
                best = merge(ys, best, level[hi]);
                *reads += 1;
            }
        }
        best
    }
}

/// The same answer as [`Tree::extremes`] by a plain pass over the points.
pub(crate) fn scan(ys: &[f64], lo: usize, hi: usize, reads: &mut u64) -> [u32; 2] {
    let mut best = [NONE; 2];
    for i in lo..hi.min(ys.len()) {
        best = merge(ys, best, point(ys, i));
    }
    *reads += hi.min(ys.len()).saturating_sub(lo) as u64;
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A seeded generator (a 64-bit LCG's high bits).
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            usize::try_from(self.0 >> 33).unwrap() % n
        }
    }

    /// Seeded values in 0..1,000, so ties are common; a tenth missing.
    fn values(n: usize, seed: u64) -> Vec<f64> {
        let mut rng = Rng(seed);
        (0..n)
            .map(|_| match rng.below(10_000) {
                r if r % 10 == 0 => f64::NAN,
                r => f64::from(u16::try_from(r % 1_000).unwrap()),
            })
            .collect()
    }

    #[test]
    fn one_million_points_take_the_designs_node_count() {
        assert_eq!(shape(1_000_000).sum::<usize>(), 66_669);
        assert_eq!(shape(1_000_000).count(), 5);
        assert_eq!(shape(TREE_MIN).collect::<Vec<_>>(), [256, 16, 1]);
    }

    #[test]
    fn appends_match_a_build_and_write_a_node_a_level() {
        let ys = values(70_000, 7);
        let mut grown = Tree::default();
        grown.build(&ys[..TREE_MIN]);
        let mut most = 0;
        for n in TREE_MIN + 1..=ys.len() {
            most = most.max(grown.push(&ys[..n]));
        }
        let mut built = Tree::default();
        built.build(&ys);
        assert_eq!(grown.depth, built.depth);
        assert_eq!(grown.levels[..grown.depth], built.levels[..built.depth]);
        // 70,000 points: 5 levels, after the top split at 4,097 and 65,537.
        assert_eq!(built.depth, 5);
        assert!(most <= 5, "an append wrote {most} nodes");
    }

    #[test]
    fn an_append_at_one_million_writes_at_most_five_nodes() {
        let ys = values(1_000_001, 11);
        let mut tree = Tree::default();
        tree.build(&ys[..1_000_000]);
        assert_eq!(tree.nodes(), 66_669);
        assert_eq!(tree.push(&ys), 5);
    }

    #[test]
    fn a_reserve_holds_the_whole_tree() {
        let ys = values(20_000, 3);
        let mut tree = Tree::default();
        tree.reserve(ys.len());
        let room: Vec<usize> = tree.levels.iter().map(Vec::capacity).collect();
        tree.build(&ys[..TREE_MIN]);
        for n in TREE_MIN + 1..=ys.len() {
            tree.push(&ys[..n]);
        }
        let after: Vec<usize> = tree.levels.iter().map(Vec::capacity).collect();
        assert_eq!(room, after, "the tree grew past its reserve");
    }

    #[test]
    fn extremes_match_a_scan_with_ties_and_missing_values() {
        let ys = values(9_000, 5);
        let mut tree = Tree::default();
        tree.build(&ys);
        let mut rng = Rng(99);
        for _ in 0..5_000 {
            let a = rng.below(ys.len());
            let b = rng.below(ys.len() + 1);
            let (lo, hi) = (a.min(b), a.max(b));
            let (mut r1, mut r2) = (0, 0);
            assert_eq!(
                tree.extremes(&ys, lo, hi, &mut r1),
                scan(&ys, lo, hi, &mut r2),
                "{lo}..{hi}"
            );
        }
    }
}
