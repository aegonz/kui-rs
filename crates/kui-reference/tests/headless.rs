//! The reference app's window, headless: kui-app's harness through
//! `kui::testing`, at the owner's panel size on a scripted clock.

use kui::prelude::WindowOptions;
use kui::testing::{Env, Harness};
use kui::types::srgb_to_linear;
use kui_reference::{DECK, Reference, options};

#[test]
fn the_first_frame_runs_then_an_idle_window_does_no_work() {
    let mut harness = Harness::with_config(Env::PANEL, options().config, Reference);
    let core = harness.core();
    assert_eq!((core.builds(), core.clean()), (1, 0), "one full frame");
    // kui-app's idle floor: settled, then 30 refreshes that build and
    // present nothing, run no link and arm no deadline.
    harness.assert_idle(30);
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

/// The options hold the deck, as the layer's colour and as the clear the
/// first frame covers the layer with. The control: the default clear is
/// not the deck, so the comparison tells them apart.
#[test]
fn the_window_and_its_clear_are_the_deck() {
    let options = options();
    assert_eq!(options.background, DECK);
    let [r, g, b, _] = DECK.to_f32();
    let deck = [r, g, b].map(|c| f64::from(srgb_to_linear(c)));
    let clear = options.renderer.clear;
    assert_eq!(
        [clear.r, clear.g, clear.b, clear.a],
        [deck[0], deck[1], deck[2], 1.0]
    );
    let default = WindowOptions::default().renderer.clear;
    assert_ne!(
        [default.r, default.g, default.b, default.a],
        [clear.r, clear.g, clear.b, clear.a]
    );
}
