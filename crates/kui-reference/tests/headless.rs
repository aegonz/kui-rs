//! The reference app's window, headless: kui-app's harness through
//! `kui::testing`, at the owner's panel size on a scripted clock.

use kui::testing::{Env, Harness, Step};
use kui_reference::{DECK, Reference, options};

#[test]
fn the_first_frame_runs_then_an_idle_window_does_no_work() {
    let mut harness = Harness::new(Env::PANEL, Reference);
    let core = harness.core();
    assert_eq!((core.builds(), core.clean()), (1, 0), "one full frame");
    assert!(
        !harness.link_running() && harness.armed().is_none(),
        "the link stopped and nothing armed"
    );
    assert_eq!(harness.steps(30), Step::default(), "30 idle refreshes");
    // The control: the counts see work when there is some. A pointer move
    // is a build that shows nothing new.
    harness.pointer_move(400.0, 300.0);
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 0),
        "{step:?}"
    );
}

#[test]
fn the_window_shows_the_deck() {
    let options = options();
    assert_eq!(options.background, DECK);
    assert!(DECK.is_opaque());
}
