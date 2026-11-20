//! The floors (HA6), each with a planted-failure control.

use kui_app::testing::{Env, Harness};
use kui_app::{Build, Content};
use kui_core::cells::{Latest, LatestTx, Shared};
use kui_counters::alloc::Counting;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// A content that reads a counter and a book, counts `visits` node visits
/// a build, and shows a frame when the counter moved. Planted faults:
/// `feedback` writes the counter from inside its own build; `allocates`
/// allocates in every build.
#[derive(Default)]
struct Ticker {
    count: Option<Latest<u64>>,
    book: Option<Shared<Vec<u32>>>,
    shown: u64,
    visits: u32,
    feedback: Option<LatestTx<u64>>,
    allocates: bool,
}

impl Content for Ticker {
    fn build(&mut self, frame: &mut Build<'_>) -> bool {
        for _ in 0..self.visits {
            frame.visits().node(1);
        }
        if self.allocates {
            drop(std::hint::black_box(vec![0_u8; 32]));
        }
        if let Some(book) = &self.book {
            std::hint::black_box(frame.shared(book)[0]);
        }
        let Some(count) = &self.count else {
            return frame.full();
        };
        let now = frame.latest(count);
        if let Some(feedback) = &mut self.feedback {
            feedback.store(now + 1);
        }
        let new = now != self.shown;
        self.shown = now;
        new
    }
}

/// A settled harness on a `Ticker` with its counter's writer.
fn ticker(visits: u32) -> (Harness<Ticker>, LatestTx<u64>) {
    let mut harness = Harness::new(Env::PANEL, Ticker::default());
    let (count, tx) = harness.latest(0);
    let ticker = harness.core_mut().content_mut();
    ticker.count = Some(count);
    ticker.visits = visits;
    (harness, tx)
}

#[test]
fn idle_floor() {
    let (mut harness, _tx) = ticker(0);
    harness.assert_idle(60);
}

/// Planted: a build that writes a cell it reads asks for the next frame.
#[test]
#[should_panic(expected = "idle floor")]
fn idle_floor_control() {
    let (mut harness, _tx) = ticker(0);
    let (count, feedback) = harness.latest(0);
    let ticker = harness.core_mut().content_mut();
    ticker.count = Some(count);
    ticker.feedback = Some(feedback);
    // Wake it once; from then on it wakes itself.
    harness.pointer_move(1.0, 1.0);
    harness.assert_idle(60);
}

#[test]
fn clean_floor() {
    let (mut harness, _tx) = ticker(0);
    harness.assert_clean(60, |harness| harness.pointer_move(5.0, 5.0));
    // A cell written with an equal value is a build and nothing new.
    let (book, mut book_tx) = harness.shared(vec![3_u32; 8]);
    harness.core_mut().content_mut().book = Some(book);
    harness.assert_clean(60, |_| book_tx.store(vec![3; 8]));
}

/// Planted: a content that shows every frame it is asked for.
#[test]
#[should_panic(expected = "clean floor")]
fn clean_floor_control() {
    let mut harness = Harness::new(Env::PANEL, kui_app::content(|_| true));
    harness.assert_clean(60, |harness| harness.pointer_move(5.0, 5.0));
}

#[test]
fn allocation_floor() {
    let (mut harness, mut tx) = ticker(4);
    let mut count = 0;
    harness.assert_no_allocs(120, |_| {
        count += 1;
        tx.store(count);
    });
}

/// Planted: a build that allocates.
#[test]
#[should_panic(expected = "allocation floor")]
fn allocation_floor_control() {
    let (mut harness, mut tx) = ticker(0);
    harness.core_mut().content_mut().allocates = true;
    let mut count = 0;
    harness.assert_no_allocs(120, |_| {
        count += 1;
        tx.store(count);
    });
}

/// Until S4's phases count, the content counts: 31 node visits and one
/// ingest call a tick, at the bound of 32.
#[test]
fn visit_floor() {
    let (mut harness, mut tx) = ticker(31);
    let mut count = 0;
    harness.assert_visits(120, 32, |_| {
        count += 1;
        tx.store(count);
    });
}

/// Planted: one visit over the bound.
#[test]
#[should_panic(expected = "visit floor")]
fn visit_floor_control() {
    let (mut harness, mut tx) = ticker(32);
    let mut count = 0;
    harness.assert_visits(120, 32, |_| {
        count += 1;
        tx.store(count);
    });
}
