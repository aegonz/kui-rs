//! The LSD radix sort of `(radix key, row key)` pairs: stable, so pairs
//! that arrive in key order keep it among equal radix keys.
//!
//! - One pass finds the least and the greatest radix key, and the digits
//!   are read from each key less the least one. So the passes follow the
//!   span of the values, not their size: amounts around zero, whose sign
//!   flips every high bit, or large ids close together take as few passes
//!   as small numbers. A descending sort's flipped keys span the same.
//! - The span's bits are split evenly over the fewest passes whose digits
//!   are no wider than the width the pair count allows ([`width`]): wide
//!   digits save passes, but their counts cost more than a short sort.
//! - One pass reads every digit's histogram; a pass whose digit is the
//!   same for every pair (one bucket holds them all) is skipped.
//!
//! The sort ping-pongs between the caller's two buffers and asks the caller
//! whether to go on after each pass: a `false` abandons it, leaving both
//! buffers' contents unspecified.

/// A pair the sorts order: the radix key (already mirrored for a
/// descending sort) and the row key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pair {
    pub(crate) rk: u64,
    pub(crate) key: u32,
}

/// From this many pairs up the radix sort takes the place of a comparison
/// sort. Below it, wide spans (random 64-bit keys) cost it more: its
/// histograms and their prefix sums are a fixed cost.
pub(crate) const RADIX_MIN: usize = 512;

/// The widest digit for `n` pairs, in bits. Measured at 256 to 1,000,000
/// pairs over spans of 10 to 64 bits: 12 bits took the fewest cycles, or
/// within a few percent of it, from 2,048 pairs up. 16 bits ran the fewest
/// instructions at 100,000 pairs and more, but took about 20 % more
/// cycles: its 65,536 buckets miss the cache.
const fn width(n: usize) -> u32 {
    if n < 2_048 { 8 } else { 12 }
}

/// Sort `a` by radix key, stably, through `b` (any length; its contents are
/// overwritten) and `counts` (likewise). The sorted pairs end in `a`. `go`
/// is asked after each pass that ran; on `false` the sort stops and returns
/// false.
pub(crate) fn sort(
    a: &mut Vec<Pair>,
    b: &mut Vec<Pair>,
    counts: &mut Vec<u32>,
    go: &mut impl FnMut() -> bool,
) -> bool {
    let widest = width(a.len());
    sort_at(a, b, counts, widest, go)
}

/// [`sort`] with digits of at most `widest` bits.
fn sort_at(
    a: &mut Vec<Pair>,
    b: &mut Vec<Pair>,
    counts: &mut Vec<u32>,
    widest: u32,
    go: &mut impl FnMut() -> bool,
) -> bool {
    let n = a.len();
    let (least, most) = a
        .iter()
        .fold((u64::MAX, 0), |(lo, hi), p| (lo.min(p.rk), hi.max(p.rk)));
    if n < 2 || least == most {
        return true;
    }
    // The bits the span takes, split evenly over the fewest passes.
    let span = 64 - (most - least).leading_zeros();
    let digits = span.div_ceil(widest);
    let bits = span.div_ceil(digits);
    let buckets = 1_usize << bits;
    let mask = (buckets - 1) as u64;
    counts.clear();
    // Room for any span at this width, so a later sort of wider values
    // grows nothing.
    counts.reserve((64_u32.div_ceil(widest) as usize) << widest);
    counts.resize(digits as usize * buckets, 0);
    for pair in a.iter() {
        let mut rk = pair.rk - least;
        for hist in counts.chunks_exact_mut(buckets) {
            hist[(rk & mask) as usize] += 1;
            rk >>= bits;
        }
    }
    // Every slot is written by the first pass that runs.
    b.resize(n, Pair::default());
    // Keys are `u32`s, so a count fits one.
    let total = n as u32;
    let first = a[0].rk - least;
    let mut in_a = true;
    for (digit, hist) in counts.chunks_exact_mut(buckets).enumerate() {
        let shift = digit as u32 * bits;
        // A digit every pair shares moves nothing.
        if hist[((first >> shift) & mask) as usize] == total {
            continue;
        }
        // Counts to starting offsets.
        let mut at = 0;
        for slot in hist.iter_mut() {
            let count = *slot;
            *slot = at;
            at += count;
        }
        let (src, dst) = if in_a { (&*a, &mut *b) } else { (&*b, &mut *a) };
        for &pair in src.iter() {
            let bucket = (((pair.rk - least) >> shift) & mask) as usize;
            dst[hist[bucket] as usize] = pair;
            hist[bucket] += 1;
        }
        in_a = !in_a;
        if !go() {
            return false;
        }
    }
    if !in_a {
        std::mem::swap(a, b);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{Pair, sort, sort_at};

    fn pairs(keys: &[u64]) -> Vec<Pair> {
        keys.iter()
            .enumerate()
            .map(|(key, &rk)| Pair {
                rk,
                key: key as u32,
            })
            .collect()
    }

    /// Sort `keys` at every digit width, and count the passes at 8 bits.
    fn passes(keys: &[u64]) -> usize {
        let mut want = pairs(keys);
        want.sort_by_key(|pair| (pair.rk, pair.key));
        let (mut b, mut counts) = (Vec::new(), Vec::new());
        for widest in 1..=16 {
            let mut a = pairs(keys);
            assert!(sort_at(&mut a, &mut b, &mut counts, widest, &mut || true));
            assert_eq!(a, want, "{widest} bits");
        }
        let (mut a, mut ran) = (pairs(keys), 0);
        assert!(sort_at(&mut a, &mut b, &mut counts, 8, &mut || {
            ran += 1;
            true
        }));
        ran
    }

    /// Every digit width sorts stably (equal radix keys keep key order),
    /// over spans of one bit to all 64.
    #[test]
    fn the_radix_sort_is_stable_at_every_width() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for bits in [1, 2, 7, 8, 9, 15, 16, 17, 31, 33, 48, 63, 64] {
            let keys: Vec<u64> = (0..1_000).map(|_| next() >> (64 - bits)).collect();
            let _ = passes(&keys);
        }
        let _ = passes(&[u64::MAX, 0, 1, u64::MAX - 1, 0]);
        // Through the count's own width too.
        let keys: Vec<u64> = (0..5_000).map(|_| next()).collect();
        let (mut a, mut want) = (pairs(&keys), pairs(&keys));
        want.sort_by_key(|pair| (pair.rk, pair.key));
        assert!(sort(&mut a, &mut Vec::new(), &mut Vec::new(), &mut || true));
        assert_eq!(a, want);
    }

    /// The passes follow the span: values around a sign flip take as many
    /// as their range needs, equal keys none, and a digit every pair
    /// shares inside the span none either.
    #[test]
    fn the_passes_follow_the_span() {
        let around: Vec<u64> = (0..1_000_u64)
            .map(|i| (1 << 63) - 500 + i * 7 % 1_000)
            .collect();
        assert_eq!(passes(&around), 2);
        let descending: Vec<u64> = around.iter().map(|rk| !rk).collect();
        assert_eq!(passes(&descending), 2);
        assert_eq!(passes(&[3, 3, 3]), 0);
        assert_eq!(passes(&[]), 0);
        let gap: Vec<u64> = (0..1_000_u64).map(|i| (i % 5) << 56).collect();
        assert_eq!(passes(&gap), 1);
    }

    /// A `false` from `go` stops the sort.
    #[test]
    fn a_stop_ends_the_sort() {
        let mut a = pairs(&[5, 4, 3, 2, 1, 0x1_0000]);
        let (mut b, mut counts) = (Vec::new(), Vec::new());
        let mut passes = 0;
        assert!(!sort_at(&mut a, &mut b, &mut counts, 8, &mut || {
            passes += 1;
            false
        }));
        assert_eq!(passes, 1);
    }
}
