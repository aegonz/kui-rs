//! The keyed calls' rows for `cargo perfcheck` (MT-5), on one thread: a
//! headless window whose state holds a table of eight rows, served on a
//! current-thread runtime this thread drives.
//!
//! - `calls/start`: the UI thread's cost of one `Calls::try_start` inside a
//!   frame's scope, the server's wake held as in a frame: the key's row
//!   scan, the queue's send and the rows' edit. Eight keys are started a
//!   batch, timed together; between batches (untimed) the scope's end wakes
//!   the server, which answers all eight, and a frame applies them.
//! - `calls/round_trip`: one key's start in a frame's scope, the scope's
//!   end waking the parked server, and the server's poll: the start taken,
//!   a ready handler run and its ack pushed. The frame that applies the ack
//!   is untimed. One thread: it times the current-thread runtime's entry
//!   and exit, not a wake across threads.
//! - `calls/cancel_late` (F-609): the late path of an answer pushed before
//!   its cancel. Key 0's start, the server's answer pushed, a cancel in a
//!   frame before that answer is applied (the row kept for it), and the
//!   frame that applies it stale (the stamp cleared, the row free again)
//!   and reads it through `Ack::late`, as a job board reads a late 201's
//!   id. Timed from the start to the end of that frame.
//! - `calls/cancel_running` (F-617): a cancel that meets a running call.
//!   Key 0's start, taken by the server and left running (its handler's
//!   future never answers), a cancel in a frame (the server drops the call
//!   and owes its `Lost`), the frame that applies that `Lost` stale and
//!   reads it late, and the edit that forgets the row it made unsure. Timed
//!   from the start to the end of that edit.
//!
//! Each row prints one `[alloc-totals]` record over a fixed sample after a
//! warm-up, the frames that apply the acks included, so its counts are
//! exact; the gate holds them (MT-5's exit: none). The server runs on the
//! same thread, so the counts hold its work too: stricter than the exit's
//! UI-thread zero. `calls/start` re-arms each key's own settled row; a scan
//! for an unused or settled row is not timed. Wall time is advisory
//! (ADR-001), reviewed against an A/A band.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::phase::{Config, StateId, Untracked};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_tokio::calls::{Applied, Calls, Rows};
use kui_tokio::{Scope, Serve};
use tokio::runtime::Runtime;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// The table's rows, and `calls/start`'s keys a batch.
const ROWS: u32 = 8;
/// Starts before each allocation sample.
const WARMUP: u64 = 512;
/// Starts in each allocation sample.
const SAMPLE: u64 = 4_096;

kui_core::state! {
    /// A job table of plain data.
    struct Board {
        rows: Local<Rows<u32, u64, ()>>,
        calls: Untracked<Calls<u32, u64, u64, ()>>,
        scope: Untracked<Scope>,
        /// Late answers read.
        late: Untracked<u64>,
    }
}

/// A row's timed run: `iters` of it, and the time they took.
type Run = fn(&mut Row, u64) -> Duration;

/// A call's future: its answer at its first poll, or never (a cancel drops
/// it, and its drop is counted).
enum Answer {
    Now(u64),
    Never(Arc<AtomicU64>),
}

impl Future for Answer {
    type Output = Result<u64, ()>;

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        match *self {
            Self::Now(value) => Poll::Ready(Ok(value)),
            Self::Never(_) => Poll::Pending,
        }
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Self::Never(dropped) = self {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The window, its table and the runtime that serves it.
struct Row {
    harness: Harness,
    st: StateId<Board>,
    /// Calls the server has taken; each answers in the poll that takes it,
    /// unless the row's calls never answer.
    answered: Arc<AtomicU64>,
    /// Calls that never answer, dropped (by their cancels).
    dropped: Arc<AtomicU64>,
    asked: u64,
    rt: Runtime,
}

impl Row {
    /// A row whose calls answer at once, or never when `running`.
    fn new(running: bool) -> Self {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime");
        let answered = Arc::new(AtomicU64::new(0));
        let dropped = Arc::new(AtomicU64::new(0));
        let (count, drops) = (Arc::clone(&answered), Arc::clone(&dropped));
        let handler = move |key: u32, n: u64| -> Answer {
            count.fetch_add(1, Ordering::Relaxed);
            if running {
                Answer::Never(Arc::clone(&drops))
            } else {
                Answer::Now(n + u64::from(key))
            }
        };
        let mut harness = Harness::with_config(Env::PANEL, Config::default(), ());
        let st = harness.edit(|lease| {
            let (calls, rows, acks, server) =
                kui_tokio::calls::table(lease.changes(), ROWS as usize);
            let mut scope = Scope::new(rt.handle());
            scope
                .spawn(move |cancel| server.serve(cancel, Serve::default(), handler))
                .expect("an open scope");
            let st = lease.insert_state(|cx| Board {
                rows: cx.local(rows),
                calls: Untracked::new(calls),
                scope: Untracked::new(scope),
                late: Untracked::new(0),
            });
            lease.own_inbox(acks, st, |s: &mut Board, marks, ack| {
                // A late answer is read in place, as a board reads a late
                // 201's id (or learns its create's outcome is unknown).
                if let Applied::Stale { .. } | Applied::Gone(None) = ack.apply(&mut s.rows, marks)
                    && let Some((_, answer)) = ack.late()
                {
                    std::hint::black_box(answer);
                    *s.late.get_mut() += 1;
                }
            });
            st
        });
        let row = Self {
            harness,
            st,
            answered,
            dropped,
            asked: 0,
            rt,
        };
        // The server's first poll makes its table; let it park.
        row.run_until(&row.answered, 0);
        row
    }

    /// Runs the runtime on this thread until `count` (calls the server has
    /// taken, or dropped) reaches `goal`.
    fn run_until(&self, count: &AtomicU64, goal: u64) {
        self.rt.block_on(poll_fn(|cx| {
            if count.load(Ordering::Relaxed) >= goal {
                return Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            Poll::Pending
        }));
    }

    /// Starts keys `0..n` in one frame's scope and returns the time the
    /// starts took; then (untimed) the scope's end wakes the server, which
    /// answers them, and a frame applies the acks.
    fn batch(&mut self, n: u32) -> Duration {
        let (st, base) = (self.st, self.asked);
        let frame = kui_types::wake_defer::scope();
        let spent = self
            .harness
            .edit(|lease| {
                lease.update(st, |s: &mut Board, marks| {
                    let start = Instant::now();
                    for key in 0..n {
                        let started = s.calls.get_mut().try_start(
                            &mut s.rows,
                            marks,
                            key,
                            base + u64::from(key),
                        );
                        assert!(started.is_ok(), "key {key}: {started:?}");
                    }
                    start.elapsed()
                })
            })
            .expect("the state");
        drop(frame);
        self.asked += u64::from(n);
        self.run_until(&self.answered, self.asked);
        self.harness.step();
        spent
    }

    /// `calls/start`: `iters` starts in batches of [`ROWS`], the time the
    /// starts took.
    fn starts(&mut self, iters: u64) -> Duration {
        let mut spent = Duration::ZERO;
        let mut done = 0;
        while done < iters {
            let n = (iters - done).min(u64::from(ROWS)) as u32;
            spent += self.batch(n);
            done += u64::from(n);
        }
        spent
    }

    /// `calls/round_trip`: `iters` round trips of key 0, the time from
    /// each start to its ack in the inbox.
    fn round_trips(&mut self, iters: u64) -> Duration {
        let st = self.st;
        let mut spent = Duration::ZERO;
        for _ in 0..iters {
            let n = self.asked;
            let start = Instant::now();
            let frame = kui_types::wake_defer::scope();
            let started = self
                .harness
                .edit(|lease| {
                    lease.update(st, |s: &mut Board, marks| {
                        s.calls.get_mut().try_start(&mut s.rows, marks, 0, n)
                    })
                })
                .expect("the state");
            drop(frame);
            self.asked += 1;
            self.run_until(&self.answered, self.asked);
            spent += start.elapsed();
            assert!(started.is_ok(), "{started:?}");
            self.harness.step();
        }
        spent
    }

    /// `calls/cancel_late`: `iters` cycles of key 0: its start, the
    /// server's answer pushed, a cancel before the apply, and the frame
    /// that applies the answer stale and reads it late.
    fn cancel_lates(&mut self, iters: u64) -> Duration {
        let st = self.st;
        let mut spent = Duration::ZERO;
        for _ in 0..iters {
            let n = self.asked;
            let start = Instant::now();
            let frame = kui_types::wake_defer::scope();
            let started = self
                .harness
                .edit(|lease| {
                    lease.update(st, |s: &mut Board, marks| {
                        s.calls.get_mut().try_start(&mut s.rows, marks, 0, n)
                    })
                })
                .expect("the state");
            drop(frame);
            self.asked += 1;
            self.run_until(&self.answered, self.asked);
            let frame = kui_types::wake_defer::scope();
            let cancelled = self
                .harness
                .edit(|lease| {
                    lease.update(st, |s: &mut Board, marks| {
                        s.calls.get_mut().cancel(&mut s.rows, marks, 0)
                    })
                })
                .expect("the state");
            drop(frame);
            self.harness.step();
            spent += start.elapsed();
            assert!(started.is_ok(), "{started:?}");
            assert_eq!(cancelled, started.map(Some), "cancelled before the apply");
        }
        spent
    }

    /// `calls/cancel_running`: `iters` cycles of key 0: its start, taken by
    /// the server and left running, a cancel that drops it (the server owes
    /// its `Lost`), the frame that applies that `Lost` stale and reads it
    /// late, and the edit that forgets the row it made unsure. Its zero
    /// allocations are the steady state's: an `owed` the serve did not
    /// reserve would grow in the warm-up, unseen here (`tests/allocations.rs`
    /// counts the first cancels, F-623).
    fn cancel_runnings(&mut self, iters: u64) -> Duration {
        let st = self.st;
        let mut spent = Duration::ZERO;
        for _ in 0..iters {
            let n = self.asked;
            let start = Instant::now();
            let frame = kui_types::wake_defer::scope();
            let started = self
                .harness
                .edit(|lease| {
                    lease.update(st, |s: &mut Board, marks| {
                        s.calls.get_mut().try_start(&mut s.rows, marks, 0, n)
                    })
                })
                .expect("the state");
            drop(frame);
            self.asked += 1;
            self.run_until(&self.answered, self.asked);
            let frame = kui_types::wake_defer::scope();
            let cancelled = self
                .harness
                .edit(|lease| {
                    lease.update(st, |s: &mut Board, marks| {
                        s.calls.get_mut().cancel(&mut s.rows, marks, 0)
                    })
                })
                .expect("the state");
            drop(frame);
            self.run_until(&self.dropped, self.asked);
            self.harness.step();
            let forgot = self
                .harness
                .edit(|lease| {
                    lease.update(st, |s: &mut Board, marks| {
                        s.rows.edit_if(marks, |rows| {
                            let forgot = rows.forget(0);
                            (forgot, forgot)
                        })
                    })
                })
                .expect("the state");
            spent += start.elapsed();
            assert!(started.is_ok(), "{started:?}");
            assert_eq!(cancelled, started.map(Some), "cancelled while it ran");
            assert!(forgot, "the row its Lost made unsure, forgotten");
        }
        spent
    }

    /// The counts of [`SAMPLE`] starts after [`WARMUP`], with the frames
    /// that apply their acks; checks every row settled, and that the late
    /// rows read a late answer each cycle and no other row read one.
    fn sample(&mut self, run: Run, late: bool) -> AllocTotals {
        run(self, WARMUP);
        let start = Snapshot::now();
        run(self, SAMPLE);
        let counts = Snapshot::now().since(start).region(0);
        let lease = self.harness.core_mut().lease();
        let board = lease.state(self.st).expect("the state");
        let rows = board.rows.get(&lease);
        assert_eq!(rows.pending(), 0, "every call settled");
        assert!(rows.iter().all(|row| !row.is_kept()), "no row kept");
        let want = if late { WARMUP + SAMPLE } else { 0 };
        assert_eq!(*board.late.get(&lease), want, "late answers read");
        AllocTotals {
            iters: SAMPLE,
            allocs: counts.allocs,
            deallocs: counts.deallocs,
            alloc_bytes: counts.alloc_bytes,
            dealloc_bytes: counts.dealloc_bytes,
        }
    }
}

fn calls(c: &mut Criterion) {
    let mut group = c.benchmark_group("calls");
    let rows: [(&str, Run); 4] = [
        ("start", Row::starts),
        ("round_trip", Row::round_trips),
        ("cancel_late", Row::cancel_lates),
        ("cancel_running", Row::cancel_runnings),
    ];
    for (id, run) in rows {
        // Made on the first call: listing the row builds nothing.
        let mut row: Option<Row> = None;
        group.bench_function(id, move |b| {
            let row = row.get_or_insert_with(|| {
                let mut row = Row::new(id == "cancel_running");
                let totals = row.sample(run, matches!(id, "cancel_late" | "cancel_running"));
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&format!("calls/{id}"), &totals)
                );
                row
            });
            b.iter_custom(|iters| run(row, iters));
        });
    }
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = calls
);
criterion_main!(benches);
