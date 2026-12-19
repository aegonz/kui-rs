//! Pulling remembered-value updates into a session file that already holds
//! the window and its entries allocates nothing on the calling thread:
//! `SessionFile::window_mut`, `WindowSession::set_remembered` (all
//! `Remembered` variants, removals and non-finite ignores, sub 0 and
//! non-zero sub), `WindowSession::remembered`, and serializing into a
//! reused buffer.
//!
//! Counts allocations per thread so tests running in parallel in this
//! binary do not disturb one another.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use kui_session::SessionFile;
use kui_types::Remembered;

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

// SAFETY: every call forwards to the system allocator unchanged; the
// thread-local counter is const-initialized and has no destructor, so
// touching it never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract is forwarded.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract is forwarded.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is forwarded.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.with(|n| n.set(n.get() + 1));
        // SAFETY: the caller's contract is forwarded.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocations_during<R>(f: impl FnOnce() -> R) -> (R, u64) {
    let before = ALLOCATIONS.with(Cell::get);
    let out = f();
    let count = ALLOCATIONS.with(Cell::get) - before;
    (out, count)
}

#[test]
fn existing_window_mut_allocates_nothing() {
    let mut file = SessionFile::default();
    file.window_mut("main").epoch = 1;
    file.window_mut("secondary").epoch = 2;

    let (epoch, allocs) = allocations_during(|| {
        let w = file.window_mut("main");
        w.epoch += 1;
        w.epoch
    });
    assert_eq!(epoch, 2);
    assert_eq!(
        allocs, 0,
        "window_mut on an existing window must not allocate"
    );
}

#[test]
fn updating_existing_entries_allocates_nothing() {
    let mut file = SessionFile::default();
    let max_stack_key = "k".repeat(250);
    {
        let w = file.window_mut("main");
        w.set_remembered("bench.values", 0, Some(Remembered::Int(1)), 1);
        for sub in 1_u16..32 {
            w.set_remembered(
                "bench.values",
                sub,
                Some(Remembered::Int(i64::from(sub))),
                1,
            );
        }
        w.set_remembered("cols", u16::MAX, Some(Remembered::Num(1.25)), 1);
        w.set_remembered("flag", 3, Some(Remembered::Bool(false)), 1);
        w.set_remembered(
            "list",
            7,
            Some(Remembered::Row {
                row: 10,
                within: 2.5,
            }),
            1,
        );
        w.set_remembered(&max_stack_key, u16::MAX, Some(Remembered::Int(9)), 1);
    }

    let mut out = Vec::with_capacity(8192);
    serde_json::to_writer_pretty(&mut out, &file).expect("warm serialize");

    let ((), allocs) = allocations_during(|| {
        for round in 2_u32..7 {
            for sub in 0_u16..32 {
                let w = file.window_mut("main");
                w.set_remembered(
                    "bench.values",
                    sub,
                    Some(Remembered::Int(i64::from(round) * 100 + i64::from(sub))),
                    round,
                );
                out.clear();
                serde_json::to_writer_pretty(&mut out, &file).expect("serialize");
            }
            let w = file.window_mut("main");
            w.set_remembered(
                "cols",
                u16::MAX,
                Some(Remembered::Num(f64::from(round) + 0.5)),
                round,
            );
            w.set_remembered("flag", 3, Some(Remembered::Bool(round % 2 == 0)), round);
            w.set_remembered(
                "list",
                7,
                Some(Remembered::Row {
                    row: round * 10,
                    within: round as f32 + 0.25,
                }),
                round,
            );
            w.set_remembered(
                &max_stack_key,
                u16::MAX,
                Some(Remembered::Int(i64::from(round))),
                round,
            );
            // Non-finite updates are ignored without allocating and leave held values intact.
            w.set_remembered("cols", u16::MAX, Some(Remembered::Num(f64::NAN)), 99);
            w.set_remembered(
                "list",
                7,
                Some(Remembered::Row {
                    row: 999,
                    within: f32::INFINITY,
                }),
                99,
            );
            out.clear();
            serde_json::to_writer_pretty(&mut out, &file).expect("serialize end of round");
        }
    });

    assert_eq!(
        allocs, 0,
        "updating existing remembered values and serializing into a reused buffer must not allocate"
    );

    let back: SessionFile = serde_json::from_slice(&out).expect("round-trip");
    let w = back.window("main").expect("main window");
    let entries: Vec<_> = w.remembered().collect();
    assert!(entries.contains(&("bench.values", 0, Remembered::Int(600), 6)));
    assert!(entries.contains(&("bench.values", 31, Remembered::Int(631), 6)));
    assert!(entries.contains(&("cols", u16::MAX, Remembered::Num(6.5), 6)));
    assert!(entries.contains(&("flag", 3, Remembered::Bool(true), 6)));
    assert!(entries.contains(&(
        "list",
        7,
        Remembered::Row {
            row: 60,
            within: 6.25
        },
        6
    )));
    assert!(entries.contains(&(max_stack_key.as_str(), u16::MAX, Remembered::Int(6), 6)));
}

#[test]
fn reading_and_removing_entries_allocates_nothing() {
    let mut file = SessionFile::default();
    {
        let w = file.window_mut("main");
        w.set_remembered("a", 0, Some(Remembered::Int(1)), 2);
        w.set_remembered("a", 1, Some(Remembered::Int(2)), 2);
        w.set_remembered("a", u16::MAX, Some(Remembered::Bool(true)), 3);
        w.set_remembered(
            "row",
            4,
            Some(Remembered::Row {
                row: 8,
                within: 1.5,
            }),
            4,
        );
    }

    let (count, read_allocs) = allocations_during(|| {
        let w = file.window("main").expect("main window");
        w.remembered().count()
    });
    assert_eq!(count, 4);
    assert_eq!(
        read_allocs, 0,
        "iterating remembered entries must not allocate"
    );

    let ((), remove_allocs) = allocations_during(|| {
        let w = file.window_mut("main");
        w.set_remembered("a", 1, None, 0);
        w.set_remembered("a", u16::MAX, None, 0);
        w.set_remembered("missing", 42, None, 0);
    });
    assert_eq!(
        remove_allocs, 0,
        "removing remembered entries must not allocate"
    );

    let remaining: Vec<_> = file.window("main").unwrap().remembered().collect();
    assert_eq!(
        remaining,
        [
            ("a", 0, Remembered::Int(1), 2),
            (
                "row",
                4,
                Remembered::Row {
                    row: 8,
                    within: 1.5
                },
                4
            ),
        ]
    );
}
