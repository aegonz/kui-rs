//! Inserting, moving and removing a child cost the same with 10, 1,000 and
//! 100,000 siblings.
//!
//! Each size runs batches of 1,000 operations at random siblings. So that
//! every operation sees about the stated sibling count, the batch is spread
//! over enough parents that no list grows by more than a tenth during it:
//! 1,000 parents of 10 children, 10 of 1,000, one of 100,000. The reading
//! is the fastest of 15 batches per operation, which drops time the thread
//! spent preempted on a loaded machine.
//!
//! The bar: an operation at 100,000 siblings costs at most `LIMIT` times
//! what it costs at 10. A walk over the siblings would cost thousands of
//! times more; what is left is the cache, since 100,000 siblings' links do
//! not fit where 10's do.

use std::hint::black_box;
use std::time::{Duration, Instant};

use kui_core::node::{MountSpec, NodeId, NodeKind, NodeTable};
use kui_core::slots::At;

const BATCH: usize = 1_000;
const REPEATS: usize = 15;
const SIZES: [usize; 3] = [10, 1_000, 100_000];
const LIMIT: f64 = 16.0;

struct Rng(u64);

impl Rng {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }
}

/// One operation's targets: a parent, and two of its children by place.
#[derive(Clone, Copy)]
struct Op {
    parent: usize,
    a: usize,
    b: usize,
}

/// Nanoseconds per insert, move and remove with `siblings` siblings.
fn measure(siblings: usize) -> [f64; 3] {
    let parents = (10 * BATCH / siblings).max(1);
    let spec = MountSpec::new(NodeKind::new(1));
    let mut t = NodeTable::with_capacity(1 + parents * (siblings + BATCH), 0);
    let root = t.mount(None, At::End, spec).unwrap();
    let parent_ids: Vec<NodeId> = (0..parents)
        .map(|_| t.mount(Some(root), At::End, spec).unwrap())
        .collect();
    let kids: Vec<Vec<NodeId>> = parent_ids
        .iter()
        .map(|&p| {
            (0..siblings)
                .map(|_| t.mount(Some(p), At::End, spec).unwrap())
                .collect()
        })
        .collect();
    let mut rng = Rng(0x51B1_1265 ^ siblings as u64);
    let ops: Vec<Op> = (0..BATCH)
        .map(|j| Op {
            parent: j % parents,
            a: rng.below(siblings),
            b: rng.below(siblings),
        })
        .collect();
    let mut removal: Vec<usize> = (0..BATCH).collect();
    for k in (1..BATCH).rev() {
        removal.swap(k, rng.below(k + 1));
    }
    let mut inserted = vec![root; BATCH];
    let mut best = [Duration::MAX; 3];
    for _ in 0..REPEATS {
        let start = Instant::now();
        for (slot, op) in inserted.iter_mut().zip(&ops) {
            let anchor = kids[op.parent][op.a];
            *slot = t
                .mount(Some(parent_ids[op.parent]), At::Before(anchor), spec)
                .unwrap();
        }
        best[0] = best[0].min(start.elapsed());

        let start = Instant::now();
        for op in &ops {
            let row = &kids[op.parent];
            t.move_to(row[op.a], At::After(row[op.b])).unwrap();
        }
        best[1] = best[1].min(start.elapsed());

        let start = Instant::now();
        for &k in &removal {
            black_box(t.unmount(inserted[k], |_| ()).unwrap());
        }
        best[2] = best[2].min(start.elapsed());
    }
    for (p, row) in parent_ids.iter().zip(&kids) {
        assert_eq!(t.children(*p).unwrap().len(), row.len());
    }
    best.map(|d| d.as_nanos() as f64 / BATCH as f64)
}

#[test]
fn child_operations_do_not_scale_with_the_sibling_count() {
    let readings: Vec<[f64; 3]> = SIZES.iter().map(|&n| measure(n)).collect();
    println!("ns per operation (fastest of {REPEATS} batches of {BATCH}):");
    println!(
        "{:>10} {:>9} {:>9} {:>9}",
        "siblings", "insert", "move", "remove"
    );
    for (n, r) in SIZES.iter().zip(&readings) {
        println!("{n:>10} {:>9.1} {:>9.1} {:>9.1}", r[0], r[1], r[2]);
    }
    let small = readings[0];
    let large = readings[2];
    for (k, name) in ["insert", "move", "remove"].iter().enumerate() {
        // A floor of 5 ns keeps a reading at the timer's resolution from
        // making the ratio meaningless.
        let ratio = large[k] / small[k].max(5.0);
        println!("{name}: 100,000 / 10 = {ratio:.2}");
        assert!(
            ratio <= LIMIT,
            "{name} at 100,000 siblings costs {ratio:.1} times what it costs at 10"
        );
    }
}
