//! The frame step: a kui-core window at the panel's size, through
//! kui-host's real window loop on a scripted clock.

use kui_app::testing::{Env, Harness, Step};
use kui_app::{Build, Content, content};
use kui_core::cells::{Latest, Shared};
use kui_core::node::{MountSpec, NodeKind};
use kui_core::slots::At;

/// A content that reads a price and a book, and shows a frame when either
/// changed. Its cells are made through the harness, after it.
#[derive(Default)]
struct Quote {
    price: Option<Latest<f64>>,
    book: Option<Shared<Vec<u32>>>,
    shown: (f64, u32),
}

impl Content for Quote {
    fn build(&mut self, frame: &mut Build<'_>) -> bool {
        let (Some(price), Some(book)) = (&self.price, &self.book) else {
            return frame.full();
        };
        let now = (frame.latest(price), frame.shared(book)[0]);
        // Read twice in one frame: the same pinned value.
        assert_eq!(frame.latest(price), now.0);
        frame.visits().node(0);
        let new = now != self.shown;
        self.shown = now;
        new
    }
}

#[test]
fn a_new_harness_is_a_settled_panel_window() {
    let mut harness = Harness::new(
        Env::PANEL,
        content(|frame| {
            assert_eq!(frame.viewport(), Env::PANEL.viewport);
            frame.full()
        }),
    );
    let core = harness.core();
    assert_eq!((core.builds(), core.clean()), (1, 0), "one full frame");
    assert!(!harness.link_running() && harness.armed().is_none());
    assert_eq!(harness.steps(30), Step::default(), "then nothing");
}

#[test]
fn an_edit_is_one_frame_in_the_next_refresh() {
    let mut harness = Harness::new(Env::PANEL, content(|frame| frame.edited()));
    let id = harness.edit(|core| {
        core.nodes_mut()
            .mount(None, At::End, MountSpec::new(NodeKind::new(3)))
            .expect("a mount")
    });
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 0, 1),
        "{step:?}"
    );
    assert!(harness.core().nodes().contains(id));
    assert_eq!(harness.step().builds, 0, "one edit, one frame");
}

#[test]
fn a_cell_write_wakes_the_window_and_its_frame_reads_the_new_value() {
    let mut harness = Harness::new(Env::PANEL, Quote::default());
    let (price, mut price_tx) = harness.latest(100.0);
    let (book, mut book_tx) = harness.shared(vec![7_u32; 64]);
    let quote = harness.core_mut().content_mut();
    quote.price = Some(price);
    quote.book = Some(book);
    assert!(price_tx.store(101.5));
    let step = harness.step();
    assert_eq!((step.builds, step.frames), (1, 1), "{step:?}");
    assert_eq!(step.visits.lane(0), 1);
    assert_eq!(step.visits.ingests(), 1, "one changed cell");
    assert_eq!(harness.core().content().shown, (101.5, 7));
    book_tx.store(vec![9; 64]);
    assert!(price_tx.store(102.0));
    let step = harness.step();
    assert_eq!((step.builds, step.frames, step.visits.ingests()), (1, 1, 2));
    assert_eq!(harness.core().content().shown, (102.0, 9));
    // The same book again: a frame is built, and it is clean.
    book_tx.store(vec![9; 64]);
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 0),
        "{step:?}"
    );
}

#[test]
fn a_pointer_move_is_a_clean_build() {
    let mut harness = Harness::new(Env::PANEL, content(|frame| frame.full()));
    harness.pointer_move(400.0, 300.0);
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 0),
        "{step:?}"
    );
}

/// One script: edits, cell writes and pointer moves over 120 refreshes.
fn script() -> Vec<Step> {
    let mut harness = Harness::new(Env::PANEL, Quote::default());
    let (price, mut price_tx) = harness.latest(0.0);
    let (book, mut book_tx) = harness.shared(vec![0_u32; 16]);
    let quote = harness.core_mut().content_mut();
    quote.price = Some(price);
    quote.book = Some(book);
    (0..120_u32)
        .map(|refresh| {
            match refresh % 4 {
                0 => {
                    price_tx.store(f64::from(refresh) + 0.5);
                }
                1 => book_tx.store(vec![refresh; 16]),
                2 => harness.pointer_move(f32::from(refresh as u16), 10.0),
                _ => {
                    harness
                        .edit(|core| {
                            core.nodes_mut().mount(
                                None,
                                At::Start,
                                MountSpec::new(NodeKind::new(1)),
                            )
                        })
                        .expect("a mount");
                }
            }
            harness.step()
        })
        .collect()
}

#[test]
fn two_runs_of_one_script_step_alike() {
    let first = script();
    assert!(first.iter().all(|step| step.builds == 1), "{first:?}");
    assert_eq!(first, script());
}
