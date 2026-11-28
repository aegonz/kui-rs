//! B2 (k-design §6): results reach the UI only through kui-core's sinks,
//! then the window's `Changes`, then its wake: at most one wake a frame,
//! however many results land. Eight tasks store 10,000 `Latest` values and
//! push 1,000 merged events between two frames; the window hears at most
//! frames + 1 wakes, and at least one a frame. The control is the same
//! frames with a sink that also wakes per write, which the count fails.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kui_core::cells::{Changes, Latest, LatestTx};
use kui_core::inbox::{Budget, Inbox, Tail};
use kui_tokio::Sender;

const TASKS: u64 = 8;
const STORES: u64 = 10_000;
const PUSHES: u64 = 1_000;
const FRAMES: usize = 4;

/// The window's wake, counted.
fn counted_changes() -> (Changes, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    let changes = Changes::new(64, move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    (changes, wakes)
}

/// The merge: the newest event wins the tail.
const NEWEST: Tail<u64> = Tail(|tail, new| {
    *tail = (*tail).max(*new);
    true
});

/// Four frames of results: eight tasks store and push between two frames,
/// then the window takes its changes and drains. With `per_write`, each
/// task also calls the window's wake beside every store, as a sink that
/// wakes per write (an event-loop proxy per result) would. The wakes heard,
/// and the frames.
fn frames_of_results(per_write: bool) -> (usize, usize) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("a runtime");
    let (changes, wakes) = counted_changes();
    let (cells, mut writers): (Vec<Latest<u64>>, Vec<LatestTx<u64>>) =
        (0..TASKS).map(|_| Latest::new(&changes, 0_u64)).unzip();
    let (mut inbox, tx) = Inbox::new(&changes, 4, NEWEST);
    let mut frames = 0;
    for frame in 0..FRAMES as u64 {
        // Between two frames: eight tasks, flat out, each storing into its
        // own cell and pushing into the one merged inbox.
        let tasks: Vec<_> = std::mem::take(&mut writers)
            .into_iter()
            .map(|mut writer| {
                let mut sender = Sender::new(tx.clone());
                let wakes = Arc::clone(&wakes);
                runtime.spawn(async move {
                    for n in 0..STORES / TASKS {
                        writer.store(frame * STORES + n + 1);
                        if per_write {
                            wakes.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    for n in 0..PUSHES / TASKS {
                        sender.send(n).await.expect("the inbox is open");
                    }
                    writer
                })
            })
            .collect();
        for task in tasks {
            writers.push(runtime.block_on(task).expect("a task finished"));
        }
        // The frame: the window takes its changes and drains.
        frames += 1;
        let mut marked = Vec::new();
        assert!(
            changes.take(|id| marked.push(id)),
            "the results marked the window"
        );
        for cell in &cells {
            assert!(
                marked.contains(&cell.id()),
                "a cell's stores were not marked"
            );
        }
        assert!(inbox.drain(Budget::UNLIMITED, |_| {}).applied >= 1);
    }
    (wakes.load(Ordering::SeqCst), frames)
}

#[test]
fn results_wake_the_window_at_most_once_a_frame() {
    let (wakes, frames) = frames_of_results(false);
    assert!(
        wakes <= frames + 1,
        "{wakes} wakes over {frames} frames of {} results each",
        STORES + PUSHES
    );
    // Each frame's results follow a take that emptied the change set, so
    // each frame was woken: a sink that never wakes fails here.
    assert!(wakes >= frames, "{wakes} wakes over {frames} frames");
}

/// The control: the same frames, with a sink that also wakes per write,
/// fail the count.
#[test]
fn control_a_wake_per_write_fails_the_count() {
    let (wakes, frames) = frames_of_results(true);
    assert!(
        wakes > frames + 1,
        "control: {wakes} wakes over {frames} frames"
    );
}
