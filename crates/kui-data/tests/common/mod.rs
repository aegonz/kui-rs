//! What the engine and worker tests share: an oracle written apart from
//! the engine (a comparison sort over the rows' own fields), the rows'
//! generators, and a check of a publication against the oracle.

#![allow(dead_code)]

use std::cmp::Ordering;
use std::collections::BTreeMap;

use kui_data::Publication;
use kui_data::SortSpec;
use kui_data::ab::{AMOUNT, BLANK, Below, GROUP, NAME, Rng, Row, VALUE};

/// Whether `row`'s cell in `col` is blank.
pub fn blank(row: &Row, col: u8) -> bool {
    match col {
        VALUE => row.value == BLANK,
        NAME => row.name == [0; 16],
        _ => false,
    }
}

/// The two rows' cells in `col`, compared in full (for the text column,
/// all 16 bytes).
pub fn by_cell(a: &Row, b: &Row, col: u8) -> Ordering {
    match col {
        VALUE => a.value.cmp(&b.value),
        AMOUNT => a.amount.cmp(&b.amount),
        GROUP => a.group.cmp(&b.group),
        NAME => a.name.cmp(&b.name),
        _ => Ordering::Equal,
    }
}

/// Whether `query` keeps `row`.
pub fn keeps(row: &Row, query: Option<Below>) -> bool {
    query.is_none_or(|q| row.group < q.0)
}

/// The order the engine must publish: the kept keys, blanks last in both
/// directions (by key), the rest by cell, mirrored under `Desc`, then by
/// key ascending; with no column, by key (descending under `Desc`).
pub fn oracle(live: &BTreeMap<u32, Row>, sort: SortSpec, query: Option<Below>) -> Vec<u32> {
    let mut keys: Vec<u32> = live
        .iter()
        .filter(|(_, row)| keeps(row, query))
        .map(|(&key, _)| key)
        .collect();
    keys.sort_by(|&x, &y| {
        let (a, b) = (&live[&x], &live[&y]);
        let Some(col) = sort.col else {
            return if sort.is_desc() { y.cmp(&x) } else { x.cmp(&y) };
        };
        match (blank(a, col), blank(b, col)) {
            (true, true) => x.cmp(&y),
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => {
                let cell = by_cell(a, b, col);
                let cell = if sort.is_desc() { cell.reverse() } else { cell };
                cell.then(x.cmp(&y))
            }
        }
    });
    keys
}

/// The totals the engine must publish: the amount, and the value with a
/// blank as 0, summed in `i128` over the kept rows.
pub fn sums(live: &BTreeMap<u32, Row>, query: Option<Below>) -> [i128; 8] {
    let mut totals = [0; 8];
    for row in live.values().filter(|row| keeps(row, query)) {
        totals[0] += i128::from(row.amount);
        totals[1] += if row.value == BLANK {
            0
        } else {
            i128::from(row.value)
        };
    }
    totals
}

/// Whether the keys present in both `before` and `after` kept their
/// relative order.
pub fn same_relative_order(before: &[u32], after: &[u32]) -> bool {
    let len = before
        .iter()
        .chain(after)
        .copied()
        .max()
        .map_or(0, |k| k as usize + 1);
    let mut at = vec![u32::MAX; len];
    for (i, &key) in before.iter().enumerate() {
        at[key as usize] = i as u32;
    }
    let mut last = None;
    for &key in after {
        let was = at[key as usize];
        if was == u32::MAX {
            continue;
        }
        if last.is_some_and(|last| was < last) {
            return false;
        }
        last = Some(was);
    }
    true
}

/// Check `p` against the oracle: the order, its inverse, the count, the
/// totals and the sort; and, if the keys in both `shown` (the order the UI
/// applied last) and `p` changed their relative order, the flag.
pub fn check(
    p: &Publication,
    live: &BTreeMap<u32, Row>,
    sort: SortSpec,
    query: Option<Below>,
    shown: &[u32],
) {
    let want = oracle(live, sort, query);
    assert_eq!(
        p.order(),
        &want[..],
        "the order (sort {sort:?}, query {query:?})"
    );
    assert_eq!(p.count() as usize, want.len(), "the count");
    for (at, &key) in want.iter().enumerate() {
        assert_eq!(p.pos_of(key), Some(at as u32), "the inverse of key {key}");
    }
    for (&key, row) in live {
        if !keeps(row, query) {
            assert_eq!(p.pos_of(key), None, "a key the query drops has no place");
        }
    }
    for &key in p.released() {
        assert!(!live.contains_key(&key), "a released key {key} is not live");
        assert_eq!(p.pos_of(key), None, "a released key {key} has no place");
    }
    assert_eq!(p.totals(), &sums(live, query), "the totals");
    assert_eq!(p.sort(), sort, "the sort");
    if !same_relative_order(shown, p.order()) {
        assert!(p.reordered(), "keys in both orders moved: the flag is set");
    }
}

/// A text cell from a few 8-byte prefixes (long runs of equal radix keys)
/// and a short tail alphabet (ties past the prefix); one in ten blank.
pub fn name(rng: &mut Rng) -> [u8; 16] {
    const PREFIXES: [&[u8; 8]; 3] = [b"aaaaaaaa", b"aaaaaaab", b"bbbbbbbb"];
    if rng.below(10) == 0 {
        return [0; 16];
    }
    let mut name = [0; 16];
    name[..8].copy_from_slice(PREFIXES[rng.below(3) as usize]);
    for b in &mut name[8..] {
        *b = b'a' + rng.below(3) as u8;
    }
    name
}

/// A value: one in ten blank, most small (a digit most pairs share, but not
/// all), some wide.
pub fn value(rng: &mut Rng) -> i64 {
    match rng.below(10) {
        0 => BLANK,
        1..=6 => rng.below(200) as i64 - 50,
        _ => rng.below(2_000_000) as i64 - 1_000_000,
    }
}

/// A row for the oracle tests.
pub fn row(rng: &mut Rng) -> Row {
    Row {
        value: value(rng),
        amount: rng.below(1_000) as i64 - 300,
        group: rng.below(8) as u16,
        name: name(rng),
    }
}

/// A random sort: any column or none, either direction.
pub fn any_sort(rng: &mut Rng) -> SortSpec {
    let col = match rng.below(5) {
        0 => None,
        1 => Some(VALUE),
        2 => Some(AMOUNT),
        3 => Some(GROUP),
        _ => Some(NAME),
    };
    let mut sort = SortSpec::KEYS;
    sort.col = col;
    if rng.below(2) == 0 {
        sort.dir = kui_data::Dir::Desc;
    }
    sort
}

/// A random query, or none.
pub fn any_query(rng: &mut Rng) -> Option<Below> {
    (rng.below(3) != 0).then(|| Below(rng.below(9) as u16))
}
