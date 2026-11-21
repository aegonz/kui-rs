//! The exit's scene (`examples/exit.rs`) in the headless harness, at the
//! panel's size with pixels: a click on the button moves every bar on
//! glass in the click's own frame. Needs a Metal adapter: no adapter is a
//! failure.

#[expect(
    dead_code,
    reason = "the example's main opens a window; the test drives its scene"
)]
#[path = "../examples/exit.rs"]
mod exit;

use exit::{BAR_COLOR, BARS, BASE, BUTTON, Exit};
use kui_app::testing::{Env, Harness};
use kui_core::node::LaneBits;
use kui_core::phase;

/// The pixel at (`x`, `y`) points, as R, G, B, A.
fn pixel(pixels: &[u8], env: Env, x: f32, y: f32) -> [u8; 4] {
    let viewport = env.viewport;
    let at = ((y * viewport.scale) as usize * viewport.width as usize
        + (x * viewport.scale) as usize)
        * 4;
    let bgra = &pixels[at..at + 4];
    [bgra[2], bgra[1], bgra[0], bgra[3]]
}

fn drawn(harness: &Harness) -> Option<u32> {
    harness
        .body::<Exit>(harness.root())
        .expect("the scene")
        .drawn()
}

/// A down on the button is a click: its own frame presents, and every bar
/// moves. Control: a down beside the button is no click, and the frame
/// shows nothing.
#[test]
fn a_click_on_the_button_moves_every_bar_in_its_own_frame() {
    let env = Env::PANEL.with_pixels();
    let mut harness = Harness::new(env, Exit::new(env.viewport.scale));
    let root = harness.root();
    // The runner sets the scene up before its first frame, which paints
    // it; the harness has drawn one already, so the paint runs again.
    harness.edit(|lease| {
        exit::setup(lease, root);
        lease.dirty(root, LaneBits::from_bits(1 << phase::PAINT));
    });
    harness.steps(4);
    assert_eq!(drawn(&harness), Some(0));
    let before = harness.pixels();
    let [left, top, right, bottom] = BUTTON;
    let (x, y) = ((left + right) / 2.0, (top + bottom) / 2.0);

    harness.pointer_button(true, right + 20.0, y);
    let step = harness.step();
    assert_eq!(step.visits.dispatches(), 1, "{step:?}");
    assert_eq!(
        step.frames, 0,
        "a down beside the button shows nothing: {step:?}"
    );
    assert_eq!(drawn(&harness), Some(0));
    assert_eq!(before, harness.pixels());

    harness.pointer_button(true, x, y);
    let step = harness.step();
    assert_eq!(step.frames, 1, "the click's own frame presents: {step:?}");
    assert_eq!(drawn(&harness), Some(1));
    let after = harness.pixels();
    for index in 0..BARS {
        let ([left, old, right, _], [_, new, _, _]) = (Exit::bar(index, 0), Exit::bar(index, 1));
        assert_ne!(old, new, "bar {index} moves");
        // Between the two tops: inside the taller bar only.
        let (x, y) = ((left + right) / 2.0, (old + new) / 2.0);
        let (taller, shorter) = if new < old {
            (&after, &before)
        } else {
            (&before, &after)
        };
        let bar = [BAR_COLOR.r, BAR_COLOR.g, BAR_COLOR.b, 255];
        assert_eq!(pixel(taller, env, x, y), bar, "bar {index}");
        assert_ne!(pixel(shorter, env, x, y), bar, "bar {index}");
        assert_eq!(
            pixel(&before, env, x, BASE - 1.0),
            pixel(&after, env, x, BASE - 1.0),
            "bar {index}'s foot stays"
        );
    }
    assert_eq!(
        pixel(&before, env, x, y),
        pixel(&after, env, x, y),
        "the button stays"
    );
}
