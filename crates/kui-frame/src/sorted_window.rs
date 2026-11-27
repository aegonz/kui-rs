//! [`SortedWindow`]: a sliding window of samples kept sorted as it slides,
//! for the frame loop's order statistics (the stage cost's p95, the
//! presented grid's median period).

/// A sliding window of the last `N` `u64` samples, kept sorted as it slides.
///
/// A push is O(1) when the window is full and the sample equals the one it
/// evicts, and a binary search and one shift (O(log N + N)) otherwise, so
/// order statistics (`p95`, median) read in O(1) with no heap allocation
/// and no full-window copy or re-sort.
#[derive(Clone, Debug)]
pub struct SortedWindow<const N: usize> {
    ring: [u64; N],
    sorted: [u64; N],
    len: usize,
    next: usize,
}

impl<const N: usize> SortedWindow<N> {
    /// An empty window.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ring: [0; N],
            sorted: [0; N],
            len: 0,
            next: 0,
        }
    }

    /// Empty the window.
    pub const fn clear(&mut self) {
        self.len = 0;
        self.next = 0;
    }

    /// Samples held (at most `N`).
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether it holds no sample.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The samples held, oldest first.
    pub fn oldest_first(&self) -> impl Iterator<Item = u64> + '_ {
        let split = if self.len == N { self.next } else { 0 };
        self.ring[split..self.len]
            .iter()
            .chain(&self.ring[..split])
            .copied()
    }

    /// Push `value`, evicting the oldest sample when full. Returns `true` if
    /// the sorted multiset changed, or `false` when full and `value` equaled
    /// the evicted sample.
    #[inline]
    pub fn push(&mut self, value: u64) -> bool {
        if self.len == N {
            let evicted = self.ring[self.next];
            self.ring[self.next] = value;
            self.next = (self.next + 1) % N;
            if value == evicted {
                return false;
            }
            let old_idx = self.sorted.partition_point(|&x| x < evicted);
            debug_assert!(old_idx < N && self.sorted[old_idx] == evicted);
            if value > evicted {
                let rel = self.sorted[old_idx + 1..].partition_point(|&x| x < value);
                let dst = old_idx + rel;
                if dst > old_idx {
                    self.sorted.copy_within((old_idx + 1)..=dst, old_idx);
                }
                self.sorted[dst] = value;
            } else {
                let dst = self.sorted[..old_idx].partition_point(|&x| x < value);
                if dst < old_idx {
                    self.sorted.copy_within(dst..old_idx, dst + 1);
                }
                self.sorted[dst] = value;
            }
            true
        } else {
            self.ring[self.next] = value;
            self.next = (self.next + 1) % N;
            let pos = self.sorted[..self.len].partition_point(|&x| x < value);
            if pos < self.len {
                self.sorted.copy_within(pos..self.len, pos + 1);
            }
            self.sorted[pos] = value;
            self.len += 1;
            true
        }
    }

    /// The `index`-th smallest sample (`0 <= index < self.len()`).
    #[inline]
    #[must_use]
    pub const fn nth(&self, index: usize) -> u64 {
        self.sorted[index]
    }
}

impl<const N: usize> Default for SortedWindow<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::SortedWindow;

    /// Every push against a ring sorted in full: the order statistics, and
    /// `push`'s answer (false only when a full window evicts its equal).
    #[test]
    fn a_sorted_window_matches_a_full_sort_at_every_step() {
        const N: usize = 16;
        let mut window = SortedWindow::<N>::new();
        let mut ring: Vec<u64> = Vec::new();
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        // The window's ring slot of `step` counts from the last clear.
        let mut base = 0;
        for step in 0..400_usize {
            if step == 200 {
                window.clear();
                ring.clear();
                base = step;
            }
            let at = (step - base) % N;
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let full = ring.len() == N;
            let value = match step % 7 {
                // The sample this push evicts once full: the unchanged path.
                0 if full => ring[at],
                1 => 7,
                2 => 0,
                3 => u64::MAX,
                _ => (x >> 33) % 64,
            };
            let evicted = full.then(|| ring[at]);
            let changed = window.push(value);
            if full {
                ring[at] = value;
            } else {
                ring.push(value);
            }
            assert_eq!(changed, evicted != Some(value), "step {step}");
            let oldest_first: Vec<u64> = if full {
                (1..=N).map(|age| ring[(at + age) % N]).collect()
            } else {
                ring.clone()
            };
            assert_eq!(
                window.oldest_first().collect::<Vec<_>>(),
                oldest_first,
                "step {step}"
            );
            let mut sorted = ring.clone();
            sorted.sort_unstable();
            assert_eq!(window.len(), sorted.len(), "step {step}");
            for (i, &v) in sorted.iter().enumerate() {
                assert_eq!(window.nth(i), v, "step {step} rank {i}");
            }
        }
    }
}
