//! Stable comparison sorts and merges over the engine's scratch, with no
//! allocation: the tie pass's sort of a run of equal radix keys, and the
//! merge of moved keys back into the order.

use std::cmp::Ordering;

/// Runs this short are sorted by insertion before the merge passes.
const RUN: usize = 24;

/// Items between two checks of a sort: a multiple of [`RUN`].
const CHECK: usize = 4_096 / RUN * RUN;

/// Sort `a` stably by `cmp`, through `tmp` (at least `a`'s length). `go` is
/// asked every [`CHECK`] items of each pass; on `false` the sort stops and
/// returns false, leaving the contents of both unspecified.
pub(crate) fn sort_by<T: Copy>(
    a: &mut [T],
    tmp: &mut [T],
    cmp: &mut impl FnMut(&T, &T) -> Ordering,
    go: &mut impl FnMut() -> bool,
) -> bool {
    let n = a.len();
    for part in a.chunks_mut(CHECK) {
        for run in part.chunks_mut(RUN) {
            insertion(run, cmp);
        }
        if part.len() == CHECK && !go() {
            return false;
        }
    }
    if n <= RUN {
        return true;
    }
    let tmp = &mut tmp[..n];
    let mut width = RUN;
    let mut in_a = true;
    // Across passes: a run just under `CHECK` is asked about too.
    let mut since = 0;
    while width < n {
        let (src, dst) = if in_a {
            (&*a, &mut *tmp)
        } else {
            (&*tmp, &mut *a)
        };
        let mut start = 0;
        while start < n {
            let mid = (start + width).min(n);
            let end = (start + 2 * width).min(n);
            let (left, right) = (&src[start..mid], &src[mid..end]);
            if !merge(left, right, &mut dst[start..end], cmp, &mut since, go) {
                return false;
            }
            start = end;
        }
        in_a = !in_a;
        width *= 2;
    }
    if !in_a {
        a.copy_from_slice(tmp);
    }
    true
}

/// Whether `a` is sorted by `cmp` (each pair of neighbours in order).
pub(crate) fn is_sorted_by<T>(a: &[T], cmp: &mut impl FnMut(&T, &T) -> Ordering) -> bool {
    a.windows(2).all(|w| cmp(&w[0], &w[1]) != Ordering::Greater)
}

/// Merge sorted `left` and `right` into `out` (their combined length),
/// stably: on a tie the left one first. `since` counts the items since `go`
/// was last asked; false if it answered false.
fn merge<T: Copy>(
    left: &[T],
    right: &[T],
    out: &mut [T],
    cmp: &mut impl FnMut(&T, &T) -> Ordering,
    since: &mut usize,
    go: &mut impl FnMut() -> bool,
) -> bool {
    let (mut i, mut j) = (0, 0);
    for part in out.chunks_mut(CHECK) {
        for slot in part.iter_mut() {
            let take_right = j < right.len()
                && (i == left.len() || cmp(&left[i], &right[j]) == Ordering::Greater);
            if take_right {
                *slot = right[j];
                j += 1;
            } else {
                *slot = left[i];
                i += 1;
            }
        }
        *since += part.len();
        if *since >= CHECK {
            *since = 0;
            if !go() {
                return false;
            }
        }
    }
    true
}

/// Merge sorted `left` and `right` onto the end of `out`, stably. `right`
/// is the few moved keys and `left` the many that stayed: for each of
/// `right`, the ones of `left` before it are found by doubling steps, then
/// halving, and copied as one run. So a merge of `k` into `n` compares
/// O(k log(n / k)) times, and never more than about twice a run.
pub(crate) fn merge_into<T: Copy>(
    left: &[T],
    right: &[T],
    out: &mut Vec<T>,
    cmp: &mut impl FnMut(&T, &T) -> Ordering,
) {
    let mut rest = left;
    for y in right {
        let mut goes_first = |x: &T| cmp(x, y) != Ordering::Greater;
        // `rest[..lo]` goes before `y`; `rest[hi..]`, if any, does not.
        let (mut lo, mut hi) = (0, 0);
        while hi < rest.len() && goes_first(&rest[hi]) {
            lo = hi + 1;
            hi = lo * 2;
        }
        let run = lo + rest[lo..hi.min(rest.len())].partition_point(goes_first);
        out.extend_from_slice(&rest[..run]);
        out.push(*y);
        rest = &rest[run..];
    }
    out.extend_from_slice(rest);
}

fn insertion<T: Copy>(a: &mut [T], cmp: &mut impl FnMut(&T, &T) -> Ordering) {
    for i in 1..a.len() {
        let item = a[i];
        let mut j = i;
        while j > 0 && cmp(&a[j - 1], &item) == Ordering::Greater {
            a[j] = a[j - 1];
            j -= 1;
        }
        a[j] = item;
    }
}

#[cfg(test)]
mod tests {
    use super::{merge_into, sort_by};

    /// The sort is stable at every length around the run and pass sizes.
    #[test]
    fn the_merge_sort_is_stable() {
        let mut state = 7_u32;
        for n in [0, 1, 2, 23, 24, 25, 48, 49, 100, 1_000, 4_097] {
            let mut a: Vec<(u32, u32)> = (0..n)
                .map(|i| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 28, i)
                })
                .collect();
            let mut want = a.clone();
            want.sort_by_key(|p| p.0);
            let mut tmp = vec![(0, 0); n as usize];
            assert!(sort_by(
                &mut a,
                &mut tmp,
                &mut |x, y| x.0.cmp(&y.0),
                &mut || true
            ));
            assert_eq!(a, want, "n = {n}");
        }
    }

    /// A long sort asks whether to go on in both its phases, and a no at
    /// any of the asks ends it there.
    #[test]
    fn a_stop_ends_a_long_sort() {
        const N: u32 = 20_000;
        let mut state = 5_u32;
        let items: Vec<u32> = (0..N)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                state >> 8
            })
            .collect();
        let sort = |stop: usize| {
            let (mut a, mut tmp) = (items.clone(), vec![0; items.len()]);
            let mut asks = 0;
            let ended = sort_by(&mut a, &mut tmp, &mut u32::cmp, &mut || {
                asks += 1;
                asks != stop
            });
            (ended, asks)
        };
        let (ended, asks) = sort(usize::MAX);
        assert!(ended);
        // 4 whole parts in the insertion phase, and 10 passes of 20,000.
        assert!(asks >= 40, "{asks} asks");
        for stop in 1..=asks {
            assert_eq!(sort(stop), (false, stop));
        }
    }

    /// A merge keeps the left side first on ties.
    #[test]
    fn a_merge_is_stable() {
        let mut out = Vec::new();
        merge_into(
            &[(1, 'a'), (2, 'a')],
            &[(1, 'b'), (3, 'b')],
            &mut out,
            &mut |x, y| x.0.cmp(&y.0),
        );
        assert_eq!(out, [(1, 'a'), (1, 'b'), (2, 'a'), (3, 'b')]);
    }

    /// The doubling search finds every split: each length of `left`, with
    /// `right` before, between, inside runs of equals and after, equals a
    /// stable sort; and few moved keys cost few compares.
    #[test]
    fn a_merge_equals_a_stable_sort() {
        for n in 0..70_u32 {
            for step in [1, 3] {
                let left: Vec<(u32, u32)> = (0..n).map(|i| (2 + i / step * 2, i)).collect();
                for k in [0, 1, 2, 5, n + 3] {
                    let right: Vec<(u32, u32)> = (0..k)
                        .map(|j| ((j * 2 * (n + 2)).checked_div(k).unwrap_or(0), 1_000 + j))
                        .collect();
                    let mut want = [&left[..], &right].concat();
                    want.sort_by_key(|p| p.0);
                    let mut out = Vec::new();
                    merge_into(&left, &right, &mut out, &mut |x, y| x.0.cmp(&y.0));
                    assert_eq!(out, want, "n = {n}, k = {k}, step = {step}");
                }
            }
        }
        let (left, right) = ((0..100_000).collect::<Vec<u32>>(), [5, 40_000, 99_999]);
        let (mut out, mut compares) = (Vec::new(), 0);
        merge_into(&left, &right, &mut out, &mut |x, y| {
            compares += 1;
            x.cmp(y)
        });
        assert!(compares < 150, "{compares} compares for 3 keys");
        assert!(out.is_sorted());
    }
}
