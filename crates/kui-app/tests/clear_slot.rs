//! A window's background following a palette slot (`F-350`): a frame that
//! writes the slot repaints the window in the new colour and gives the
//! native window and the surface's layer the same colour once; a write to
//! another slot, or of the colour held, changes nothing; a palette fade
//! through the slot moves the clear colour with it and gives the host its
//! target once, when it ends, even when the renderer drops the fade's last
//! frame; and a window with no clear slot keeps its background.

use std::time::Duration;

use kui_app::Viewport;
use kui_app::testing::{CompositeHarness, Env};
use kui_core::anim::Curve;
use kui_core::phase::{Body, Config};
use kui_host::event::WindowEvent;
use kui_records::PaletteEntry;
use kui_types::Color;

/// The slot the background follows: a theme's ambient `Bg`.
const BG_SLOT: u16 = 1;
const DARK: Color = Color::rgb(20, 24, 30);
const LIGHT: Color = Color::rgb(242, 245, 250);

struct Root;

impl Body for Root {}

/// A 64 × 64 window opening on `DARK`, with slot 1 holding `DARK`, its
/// background following slot 1 when `follow` is set.
fn window(follow: bool) -> CompositeHarness {
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 64,
            height: 64,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((64, 64)))
        .with_background(DARK);
    let env = if follow {
        env.with_clear_slot(BG_SLOT)
    } else {
        env
    };
    let mut harness = CompositeHarness::with_root(env, Config::default(), |cx| {
        cx.set_palette(BG_SLOT, &[PaletteEntry::from_color(DARK)])
            .expect("the slot is in range");
        Root
    });
    harness.steps(3);
    harness
}

/// The composite's first pixel as sRGB bytes (the drawable is B, G, R, A).
fn first_pixel(harness: &CompositeHarness) -> Color {
    let pixels = harness.composited_pixels();
    Color::rgba(pixels[2], pixels[1], pixels[0], pixels[3])
}

fn write(harness: &mut CompositeHarness, slot: u16, color: Color) {
    harness.edit(|lease| {
        lease
            .set_palette(slot, &[PaletteEntry::from_color(color)])
            .expect("the slot is in range");
    });
}

#[test]
fn a_write_to_the_clear_slot_repaints_and_sets_the_background_once() {
    let mut harness = window(true);
    assert_eq!(
        harness.core().background(),
        Some(DARK),
        "the slot holds the opening colour"
    );
    assert_eq!(first_pixel(&harness), DARK);
    let layers = harness.surface_backgrounds().len();

    write(&mut harness, BG_SLOT, LIGHT);
    let step = harness.step();
    assert_eq!(step.frames, 1, "one frame repaints");
    assert_eq!(harness.core().background(), Some(LIGHT));
    assert_eq!(first_pixel(&harness), LIGHT, "the clear colour");
    assert_eq!(
        &harness.surface_backgrounds()[layers..],
        &[LIGHT],
        "the layer once"
    );

    write(&mut harness, 2, Color::RED);
    harness.steps(2);
    write(&mut harness, BG_SLOT, LIGHT);
    harness.steps(2);
    assert_eq!(harness.core().background(), Some(LIGHT));
    assert_eq!(
        harness.surface_backgrounds().len(),
        layers + 1,
        "another slot, or the colour held, changes nothing"
    );
    assert_eq!(first_pixel(&harness), LIGHT);
}

#[test]
fn a_palette_fade_through_the_clear_slot_moves_the_clear_and_sets_the_background_at_its_end() {
    let mut harness = window(true);
    let layers = harness.surface_backgrounds().len();
    harness.edit(|lease| {
        lease
            .fade_palette(
                BG_SLOT,
                &[PaletteEntry::from_color(LIGHT)],
                Duration::from_millis(100),
                Curve::Linear,
            )
            .expect("the slot is in range");
    });
    let mid = harness.steps(4);
    assert_eq!(mid.frames, 4, "a frame a refresh while the fade moves");
    let pixel = first_pixel(&harness);
    assert!(
        pixel != DARK && pixel != LIGHT,
        "the clear colour moves with the fade: {pixel:?}"
    );
    assert_eq!(
        (
            harness.core().background(),
            harness.surface_backgrounds().len()
        ),
        (Some(DARK), layers),
        "the host's background waits for the fade's end"
    );
    let _ = harness.steps(16);
    assert_eq!(
        harness.core().background(),
        Some(LIGHT),
        "it ends on the target"
    );
    assert_eq!(
        &harness.surface_backgrounds()[layers..],
        &[LIGHT],
        "the layer once, with the target colour, after the fade"
    );
    assert_eq!(first_pixel(&harness), LIGHT);
    let idle = harness.steps(4);
    assert_eq!(idle.builds, 0, "the fade over, nothing builds");
}

/// Reduce Motion mid-fade snaps the fade: its event gets the one frame
/// that writes the target, the background follows once, and the window is
/// idle after it.
#[test]
fn reduce_motion_mid_fade_gets_one_frame_ending_on_the_target() {
    let mut harness = window(true);
    let layers = harness.surface_backgrounds().len();
    harness.edit(|lease| {
        lease
            .fade_palette(
                BG_SLOT,
                &[PaletteEntry::from_color(LIGHT)],
                Duration::from_millis(100),
                Curve::Linear,
            )
            .expect("the slot is in range");
    });
    let _ = harness.steps(3);
    assert_ne!(first_pixel(&harness), LIGHT, "mid-fade");
    harness.send(WindowEvent::SystemPreferencesChanged {
        reduce_motion: true,
        low_power: false,
    });
    let snap = harness.step();
    assert_eq!(snap.frames, 1, "one frame for the snap: {snap:?}");
    assert_eq!(first_pixel(&harness), LIGHT, "it ends on the target");
    assert_eq!(
        &harness.surface_backgrounds()[layers..],
        &[LIGHT],
        "the layer once, with the target"
    );
    let idle = harness.steps(4);
    assert_eq!(idle.builds, 0, "then nothing builds");
}

/// A delta the renderer drops (overflowed) hands the host no colour: the
/// frame that ends a fade holds the colour of the frame before it, a step
/// behind, and the FULL frame after it writes the target. A clean run finds
/// the fade's last frame; a second run overflows that frame alone.
#[test]
fn an_overflowed_last_fade_frame_hands_the_host_no_colour() {
    let fade = |harness: &mut CompositeHarness| {
        harness.edit(|lease| {
            lease
                .fade_palette(
                    BG_SLOT,
                    &[PaletteEntry::from_color(LIGHT)],
                    Duration::from_millis(20),
                    Curve::Linear,
                )
                .expect("the slot is in range");
        });
    };
    let mut clean = window(true);
    fade(&mut clean);
    let mut before_last = DARK;
    let mut last = None;
    for frame in 0..12 {
        let pixel = first_pixel(&clean);
        let _ = clean.step();
        if !clean.core().phases().palette_fading() {
            before_last = pixel;
            last = Some(frame);
            break;
        }
    }
    let last = last.expect("the fade ends");
    assert!(
        before_last != DARK && before_last != LIGHT,
        "the frame before the fade's last shows a step of it: {before_last:?}"
    );

    let mut harness = window(true);
    let layers = harness.surface_backgrounds().len();
    fade(&mut harness);
    for _ in 0..last {
        let _ = harness.step();
    }
    assert!(harness.core().phases().palette_fading());
    harness.core_mut().plant_overflows(1);
    let _ = harness.step();
    assert!(!harness.core().phases().palette_fading(), "its last frame");
    let _ = harness.steps(4);
    assert_eq!(
        &harness.surface_backgrounds()[layers..],
        &[LIGHT],
        "the layer once, with the target, from the FULL frame"
    );
    assert_eq!(harness.core().background(), Some(LIGHT));
    assert_eq!(first_pixel(&harness), LIGHT);
}

/// A background setup chooses is the surface layer's first colour, before
/// any frame: the harness paints it as the runner does before the window
/// shows.
#[test]
fn a_background_setup_chooses_is_painted_before_the_first_frame() {
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 64,
            height: 64,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((64, 64)))
        .with_background(DARK);
    let harness = CompositeHarness::with_root(env, Config::default(), |cx| {
        cx.set_background(LIGHT);
        Root
    });
    assert_eq!(harness.surface_backgrounds().first(), Some(&LIGHT));
    assert_eq!(harness.core().background(), Some(LIGHT));
}

#[test]
fn a_window_with_no_clear_slot_keeps_its_background() {
    let mut harness = window(false);
    let layers = harness.surface_backgrounds().len();
    write(&mut harness, BG_SLOT, LIGHT);
    harness.steps(2);
    assert_eq!(harness.core().background(), Some(DARK));
    assert_eq!(harness.surface_backgrounds().len(), layers);
    assert_eq!(first_pixel(&harness), DARK, "the clear colour stays");
}
