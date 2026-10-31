//! EXT-09 loss probe. A sort intent must never be lost while the rows are
//! replaced every 16 ms, and a filter followed by a sort must compose.
//!
//! The loss test is `#[ignore]`d: it is a release-mode measurement that every
//! tables PR gate runs explicitly with
//! `cargo test --locked --release -p kui-table --test ext09_loss_probe -- --ignored --nocapture`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use kui::RuntimeContext;
use kui_table::{
    InMemoryTableDataSource, IntentState, IntentToken, SortDirection, SortRequest,
    TableDataSnapshot, TableDataSource, TableIndex, TableLoadState,
};

type Source = InMemoryTableDataSource<u64, u64, u8>;

const CLICKS: u64 = 40;
const SETTLE_TIMEOUT: Duration = Duration::from_secs(3);
const REPLACE_PERIOD: Duration = Duration::from_millis(16);

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("probe runtime builds")
}

/// `count` rows whose values move with `generation`, so every replacement
/// changes the sorted order.
fn rows(count: u64, generation: u64) -> Vec<(u64, u64)> {
    (0..count)
        .map(|key| {
            let value = key
                .wrapping_mul(2_654_435_761)
                .wrapping_add(generation.wrapping_mul(40_503))
                % 1_000_003;
            (key, value)
        })
        .collect()
}

fn source(runtime: &tokio::runtime::Runtime, count: u64) -> Source {
    let source = Source::new(
        RuntimeContext::new(runtime.handle().clone()),
        rows(count, 0),
    )
    .expect("probe rows are valid");
    source
        .register_comparator(0, Arc::new(|left: &u64, right: &u64| left.cmp(right)))
        .expect("one comparator per column");
    source
}

fn committed_direction(source: &Source) -> Option<SortDirection> {
    source.snapshot().committed_state().sort.direction_for(&0)
}

fn wait_until(deadline: Instant, mut done: impl FnMut() -> bool) -> bool {
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(1));
    }
    true
}

/// Click a sort header `CLICKS` times, alternating direction at a varying
/// phase against a replacer thread; count the clicks whose sort never
/// commits.
fn lost_sorts(count: u64) -> u64 {
    let runtime = runtime();
    let source = source(&runtime, count);
    let stop = Arc::new(AtomicBool::new(false));
    let replacer = {
        let source = source.clone();
        let stop = Arc::clone(&stop);
        thread::spawn(move || {
            let mut generation = 1_u64;
            while !stop.load(Ordering::Acquire) {
                let token = IntentToken::fresh().expect("the token counter is not exhausted");
                let _ = source.replace(token, rows(count, generation));
                generation = generation.wrapping_add(1);
                thread::sleep(REPLACE_PERIOD);
            }
        })
    };
    let mut lost = 0;
    let mut phase = 0x9e37_79b9_u64;
    for click in 0..CLICKS {
        phase = phase
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        thread::sleep(Duration::from_millis((phase >> 33) % 17));
        let direction = if click % 2 == 0 {
            SortDirection::Ascending
        } else {
            SortDirection::Descending
        };
        let token = IntentToken::new(click + 1).expect("click tokens are nonzero");
        let receipt = source.request_sort(SortRequest::single(0, direction, token));
        assert_eq!(receipt.token(), token);
        let deadline = Instant::now() + SETTLE_TIMEOUT;
        if !wait_until(deadline, || committed_direction(&source) == Some(direction)) {
            lost += 1;
        }
    }
    stop.store(true, Ordering::Release);
    replacer.join().expect("the replacer thread exits");
    println!("ext09: rows={count} lost={lost}/{CLICKS}");
    lost
}

#[test]
#[ignore = "release-mode EXT-09 probe; every tables PR gate runs it with --release --ignored"]
fn sorts_survive_concurrent_replace_at_1k_and_100k_rows() {
    let lost_1k = lost_sorts(1_000);
    let lost_100k = lost_sorts(100_000);
    assert_eq!(
        (lost_1k, lost_100k),
        (0, 0),
        "EXT-09: a sort intent was lost under a 16 ms replace"
    );
}

#[test]
fn filter_then_sort_composes() {
    let runtime = runtime();
    let source = source(&runtime, 10);
    let replace = source.replace(
        IntentToken::new(99).expect("nonzero"),
        (0..10).map(|key| (key, key)).collect(),
    );
    let replaced = runtime.block_on(
        replace
            .completion()
            .expect("the replace is accepted")
            .settled(),
    );
    assert_eq!(
        replaced,
        IntentState::Committed,
        "ten rows with their key as value"
    );
    let slow_first_call = Arc::new(AtomicBool::new(true));
    let filter_slow = Arc::clone(&slow_first_call);
    // The filter's first call sleeps, so the sort is always admitted while
    // the filter is still pending.
    let _ = source.controls().request_filter(
        IntentToken::new(100).expect("nonzero"),
        Some(Arc::new(move |value: &u64| {
            if filter_slow.swap(false, Ordering::AcqRel) {
                thread::sleep(Duration::from_millis(20));
            }
            value.is_multiple_of(2)
        })),
    );
    let _ = source.request_sort(SortRequest::single(
        0,
        SortDirection::Descending,
        IntentToken::new(101).expect("nonzero"),
    ));
    let composed = wait_until(Instant::now() + SETTLE_TIMEOUT, || {
        let snapshot = source.snapshot();
        let committed = snapshot.committed_state();
        committed.filter_revision >= 1
            && committed.sort.direction_for(&0) == Some(SortDirection::Descending)
    });
    assert!(composed, "the filter and the sort must both commit");
    let snapshot = source.snapshot();
    assert_eq!(snapshot.row_count(), TableIndex::new(5));
    assert_eq!(snapshot.row_key(TableIndex::ZERO), TableLoadState::Ready(8));
}
