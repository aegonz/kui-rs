//! M1 exit proofs for the reference app (`RA0`), driven headless through
//! `kui::testing`:
//! - Exit #2a: `100_000` (`10^5`)-op deterministic scripted driver (1..=3 ops
//!   per step, ~0.3% resizes held out for >= 16 frames before every checkpoint,
//!   counter clicks, wheel and trackpad momentum over 1,000 labels, Latin typing
//!   with Backspace/Delete/arrows/Home/End/Shift-selection/`Cmd+A`, `Tab`/`Shift+Tab`,
//!   Enter and button submit, and live resizes) proving incremental == fresh on
//!   `Tapped.drawn` every 1,000 ops and rendered `Harness::pixels()` every
//!   25,000 ops, while asserting non-FULL deltas and partial damaged draws
//!   dominate.
//! - Exit #2c: idle window does no work initially and after all interactions
//!   (`assert_idle(120)`).
//! - Exit #2d: exact scroll viewport clipping at `1x` and `2x` (`0` exterior
//!   pixel bleed + byte-exact fresh match).
//! - A field's box does not depend on its text: typing 120 characters into
//!   either `TextField` runs `0` `Measure` and `0` `Place` visits anywhere in
//!   `RA0`.

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use common::{ScreenWidgets, collect_window_rects, locate_widgets, snapshot, spawn_app};
use kui::core::node::NodeId;
use kui::core::phase::{BUILD, MEASURE, PLACE};
use kui::prelude::*;
use kui::testing::{Env, Harness, Modifiers, NamedKey, Tapped, fonts_for};
use kui::theme::{ChromeBlock, Look, Scheme, Srgb, Themes};
use kui::types::srgb8_to_linear;
use kui::widgets::AppRoot;
use kui_reference::basics::{LIST_COUNT, Reference};
use kui_reference::{THEME, WINDOW_SIZE, app};

/// Serialize tests that start the shared GPU device's single glyph raster
/// worker (`Harness::start_glyphs`).
fn glyph_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Bound-step active tactile transitions to rest before idle or fresh-parity
/// assertions (0 extra steps when the display link is already stopped).
fn settle_motion(harness: &mut Harness) {
    for _ in 0..24 {
        if !harness.link_running() {
            break;
        }
        harness.step();
    }
    assert!(
        !harness.link_running(),
        "settle_motion: display link still running after 24 steps"
    );
}

/// The window at [`WINDOW_SIZE`], 1x, drawing pixels.
const PIXELS_1X: Env = Env::PANEL
    .with_viewport(Viewport {
        width: 1280,
        height: 800,
        scale: 1.0,
    })
    .with_pixels();

/// A view with no node: on `App`'s root every pixel is the deck's, and
/// under a bare root every pixel is the clear colour.
#[derive(PartialEq)]
struct Blank;

impl Component for Blank {
    fn view(&self, _ui: &mut Ui<'_>) {}
}

/// The window's pixels, one B, G, R, A array each.
fn pixels(harness: &Harness) -> Vec<[u8; 4]> {
    harness
        .pixels()
        .chunks_exact(4)
        .map(|p| p.try_into().expect("four channels"))
        .collect()
}

/// `colour` as an sRGB-encoded B, G, R, A pixel.
fn bgra(colour: Color) -> [u8; 4] {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a channel in 0..=1 scaled to 0..=255"
    )]
    let byte = |c: f32| (c * 255.0).round() as u8;
    let [r, g, b, a] = colour.to_f32();
    [byte(b), byte(g), byte(r), byte(a)]
}

/// A light scheme on the reference's: its ground (`Token::Bg`) the colour
/// a switch to it must show wherever no widget draws.
const LIGHT: Scheme = kui::theme_rubber::DARK_TITANIUM
    .derive("Light")
    .with_dark(false)
    .with(Token::Bg, Srgb::hex(0xF2_F1_EC));

/// [`app`]'s window with the view `root` makes, its root as `App::run`
/// builds it, and the installed theme's handle.
fn app_window<C: Component>(root: impl FnOnce(&mut Setup<'_, '_>) -> C) -> (Harness, Themes) {
    app_window_on(app(), root)
}

/// As [`app_window`], for `app`.
fn app_window_on<C: Component>(
    app: App,
    root: impl FnOnce(&mut Setup<'_, '_>) -> C,
) -> (Harness, Themes) {
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let mut themes = None;
    let harness = Harness::with_options(PIXELS_1X, app.options(), |cx| {
        app.setup(cx, |cx| {
            themes = Some(cx.themes());
            root(cx)
        })
    });
    (harness, themes.expect("the setup ran"))
}

/// Register [`LIGHT`] and switch to it, at once.
fn switch_to_light(harness: &mut Harness, themes: Themes) {
    harness.edit(|lease| {
        let light = themes.add_scheme(lease, LIGHT);
        assert!(themes.set_scheme(lease, light));
    });
    assert_eq!(harness.step().frames, 1, "the switch presents a frame");
}

#[test]
fn the_window_s_background_its_clear_and_its_bg_slot_are_one_colour() {
    let options = app().fonts(fonts_for(&app())).options();
    assert_eq!(options.title, "KUI reference");
    assert!(options.resizable, "M1 window must be resizable");
    assert_eq!(options.size, WINDOW_SIZE);
    let ground = THEME.layer_background();
    assert_eq!(
        options.background, ground,
        "the window's background is the theme's"
    );

    // The palette's Bg slot as the reference window wrote it is the
    // background, linear: its bytes through the one sRGB byte table.
    let (_, _, _, tapped) = spawn_app(PIXELS_1X, None);
    let slot = usize::from(ChromeBlock::AMBIENT.base()) + Token::Bg as usize;
    let written = tapped
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drawn
        .palette[slot];
    let [.., a] = ground.to_f32();
    let linear = [ground.r, ground.g, ground.b].map(srgb8_to_linear);
    assert_eq!(
        written.rgba,
        [linear[0], linear[1], linear[2], a],
        "palette slot Bg is the window's background"
    );

    // The clear colour (a bare root on the same options, which draws
    // nothing) is the opaque background on every pixel, and so is the deck
    // (App's root under a view that draws nothing).
    let bare = Harness::with_options(PIXELS_1X, options, |_| Root::new(Blank));
    assert!(
        pixels(&bare).iter().all(|&p| p == bgra(ground)),
        "the clear is the background"
    );
    let (deck, _) = app_window(|_| Blank);
    assert!(
        pixels(&deck).iter().all(|&p| p == bgra(ground)),
        "the deck is the background on every pixel"
    );
}

#[test]
fn after_a_scheme_switch_the_ground_shows_the_new_scheme_s_background() {
    let (dark, light) = (
        bgra(THEME.layer_background()),
        bgra(LIGHT.layer_background()),
    );
    assert_ne!(dark, light);

    // On App's root, where no widget draws (here, every pixel), the deck
    // shows the new scheme's background: with the clear fixed, only the
    // deck can turn the window light.
    let (mut blank, themes) = app_window_on(app().clear_slot(None), |_| Blank);
    assert!(pixels(&blank).iter().all(|&p| p == dark));
    switch_to_light(&mut blank, themes);
    assert!(
        pixels(&blank).iter().all(|&p| p == light),
        "every pixel no widget covers shows the new background"
    );

    // A themed root with no deck shows the new ground too: the clear
    // colour follows the Bg slot (`F-350`). Control: with the background
    // fixed, the clear colour, the old ground, stays.
    let bare_window = |clear_slot| {
        let options = app()
            .fonts(fonts_for(&app()))
            .clear_slot(clear_slot)
            .options();
        let mut bare_themes = None;
        let mut bare = Harness::with_options(PIXELS_1X, options, |cx| {
            let themes = THEME.install(cx);
            bare_themes = Some(themes);
            themes.root(Blank)
        });
        switch_to_light(&mut bare, bare_themes.expect("the setup ran"));
        bare
    };
    let following = bare_window(Some(kui::DEFAULT_CLEAR_SLOT));
    assert!(
        pixels(&following).iter().all(|&p| p == light),
        "the clear follows the scheme's background"
    );
    assert_eq!(
        following.core().background(),
        Some(LIGHT.layer_background()),
        "and so does the window's"
    );
    let fixed = bare_window(None);
    assert!(
        pixels(&fixed).iter().all(|&p| p == dark),
        "control: a fixed background keeps the old clear"
    );

    // The reference screen: the old ground shows widely before the switch
    // and nowhere after it; the window's corner shows the new one. The
    // ground is each pixel whose 3x3 block shows the old ground: a dithered
    // gradient face keeps its own tokens, and passes through the ground's
    // colour a pixel at a time.
    let (mut screen, themes) = app_window(Reference::new);
    let before = pixels(&screen);
    let grounded = before.iter().filter(|&&p| p == dark).count();
    let width = PIXELS_1X.viewport.width as usize;
    let height = before.len() / width;
    let ground: Vec<usize> = (0..before.len())
        .filter(|&at| {
            let (x, y) = (at % width, at / width);
            (x.saturating_sub(1)..=(x + 1).min(width - 1)).all(|x| {
                (y.saturating_sub(1)..=(y + 1).min(height - 1))
                    .all(|y| before[y * width + x] == dark)
            })
        })
        .collect();
    // 237,499 of the 1,024,000 at this commit: the gaps between the panels.
    assert!(
        grounded > 200_000,
        "the ground shows widely: {grounded} pixels"
    );
    switch_to_light(&mut screen, themes);
    let after = pixels(&screen);
    let kept = ground.iter().filter(|&&at| after[at] == dark).count();
    assert_eq!(
        kept,
        0,
        "no pixel keeps the old ground (of {} ground pixels)",
        ground.len()
    );
    assert_eq!(after[0], light, "the window's corner shows the new ground");
}

#[test]
fn idle_window_does_no_work_initially_and_after_interactions() {
    let env = Env::PANEL.with_viewport(Viewport {
        width: 2560,
        height: 1600,
        scale: 2.0,
    });
    let (mut harness, handles, _, _) = spawn_app(env, None);
    assert_eq!(
        (harness.core().builds(), harness.core().clean()),
        (1, 0),
        "exactly one initial FULL frame"
    );
    harness.assert_idle(120);

    // Exercise counter click, field typing, trackpad momentum scroll, and resize.
    let w = locate_widgets(&harness);
    let (ix, iy) = w.inc_btn.1.center();
    harness.pointer_click(ix, iy);
    assert!(harness.step().frames >= 1);

    let (sx, sy) = w.name_field.1.center();
    harness.pointer_click(sx, sy);
    harness.key_text("Plan");
    assert!(harness.step().frames >= 1);

    let (vx, vy) = w.scroll_vp.1.center();
    harness.pointer_move(vx, vy);
    harness.wheel_sequence(1, vx, vy, &[(0.0, -48.0)], &[(0.0, -24.0), (0.0, -12.0)]);
    assert!(harness.step().frames >= 1);

    harness.resize(2000, 1300);
    assert!(harness.step().frames >= 1);

    let snap = snapshot(harness.core_mut(), handles);
    assert_eq!(snap.count, 1);
    assert_eq!(snap.name.text(), "Plan");
    assert!(snap.scroll_offset[1] > 80.0);

    // Settled after all interactions: 120 idle refreshes do zero work.
    settle_motion(&mut harness);
    harness.assert_idle(120);

    // Positive control: a pointer move triggers a clean build (1, 1, 0).
    harness.pointer_move(10.0, 10.0);
    let step = harness.step();
    assert_eq!(
        (step.builds, step.clean, step.frames),
        (1, 1, 0),
        "{step:?}"
    );
}

/// With Full Keyboard Access off, as macOS ships, Tab passes the buttons
/// and goes from field to field.
#[test]
fn tab_passes_the_buttons_without_full_keyboard_access() {
    let env = Env::PANEL.with_viewport(Viewport {
        width: 1280,
        height: 800,
        scale: 1.0,
    });
    let (mut harness, _, _, _) = spawn_app(env, None);
    let w = locate_widgets(&harness);
    harness
        .core_mut()
        .phases_mut()
        .set_full_keyboard_access(false);
    for node in [w.name_field.0, w.note_field.0, w.name_field.0] {
        harness.key_named(NamedKey::Tab, Modifiers::NONE);
        harness.step();
        assert_eq!(harness.core().phases().focused(), Some(node));
    }
}

#[test]
fn tab_focus_order_editing_and_form_submission() {
    let env = Env::PANEL.with_viewport(Viewport {
        width: 1280,
        height: 800,
        scale: 1.0,
    });
    let (mut harness, handles, _, _) = spawn_app(env, None);
    let w = locate_widgets(&harness);

    // Tab traverses Increment -> Name -> Note -> Submit -> Increment.
    let expected = [w.inc_btn.0, w.name_field.0, w.note_field.0, w.submit_btn.0];
    for &node in &expected {
        harness.key_named(NamedKey::Tab, Modifiers::NONE);
        harness.step();
        assert_eq!(harness.core().phases().focused(), Some(node));
    }
    harness.key_named(NamedKey::Tab, Modifiers::NONE);
    harness.step();
    assert_eq!(harness.core().phases().focused(), Some(w.inc_btn.0));

    // Shift+Tab walks backward back to Submit -> Note -> Name.
    for &node in &[w.submit_btn.0, w.note_field.0, w.name_field.0] {
        harness.key_named(NamedKey::Tab, Modifiers::SHIFT);
        harness.step();
        assert_eq!(harness.core().phases().focused(), Some(node));
    }

    // Exercise typing, Home/End, arrows, Shift-selection overwrite, Backspace, Delete, Cmd+A.
    harness.key_text("TEXTX");
    harness.key_named(NamedKey::Backspace, Modifiers::NONE);
    harness.key_named(NamedKey::Home, Modifiers::NONE);
    harness.key_named(NamedKey::ArrowRight, Modifiers::SHIFT);
    harness.key_text("N");
    harness.key_named(NamedKey::End, Modifiers::NONE);
    harness.key_named(NamedKey::ArrowLeft, Modifiers::NONE);
    harness.key_named(NamedKey::Delete, Modifiers::NONE);
    harness.key_text("US");
    harness.step();
    assert_eq!(snapshot(harness.core_mut(), handles).name.text(), "NEXUS");

    harness.key_char('a', Modifiers::SUPER);
    harness.key_text("Memo");
    harness.step();
    assert_eq!(snapshot(harness.core_mut(), handles).name.text(), "Memo");

    // Tab to Note, type with Shift-selection replace, then submit via Enter.
    harness.key_named(NamedKey::Tab, Modifiers::NONE);
    harness.key_text("Draft 1");
    harness.step();
    assert_eq!(harness.core().phases().focused(), Some(w.note_field.0));
    assert_eq!(snapshot(harness.core_mut(), handles).note.text(), "Draft 1");

    harness.key_named(NamedKey::Enter, Modifiers::NONE);
    harness.step();
    let snap = snapshot(harness.core_mut(), handles);
    assert_eq!(snap.submissions, 1);
    assert_eq!(snap.last_submitted.as_str(), "#1: Memo / Draft 1");
    assert_eq!(snap.name.text(), "");
    assert_eq!(snap.note.text(), "");

    // Second submission via clicking the primary Submit button.
    let (sx, sy) = w.name_field.1.center();
    harness.pointer_click(sx, sy);
    harness.key_text("Plan");
    let (nx, ny) = w.note_field.1.center();
    harness.pointer_click(nx, ny);
    harness.key_text("Low");
    let (bx, by) = w.submit_btn.1.center();
    harness.pointer_click(bx, by);
    harness.step();
    let snap2 = snapshot(harness.core_mut(), handles);
    assert_eq!(snap2.submissions, 2);
    assert_eq!(snap2.last_submitted.as_str(), "#2: Plan / Low");
}

#[test]
fn adr027_size_boundary_typing_relayouts_nothing() {
    let env = Env::PANEL.with_viewport(Viewport {
        width: 1280,
        height: 800,
        scale: 1.0,
    });
    let (mut harness, handles, _, _) = spawn_app(env, None);
    let w = locate_widgets(&harness);

    let (sx, sy) = w.name_field.1.center();
    harness.pointer_click(sx, sy);
    harness.step();

    let baseline_rects: BTreeMap<NodeId, [f32; 4]> = collect_window_rects(&harness)
        .into_iter()
        .map(|(id, _, _, r)| (id, [r.x0, r.y0, r.x1, r.y1]))
        .collect();

    // Type 120 characters into Name: 0 Build, 0 Measure, 0 Place anywhere in RA0.
    let payload = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuvwxyz0123456789\
                   ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijkl";
    assert_eq!(payload.len(), 120);
    for chunk in payload.as_bytes().chunks(12) {
        let s = std::str::from_utf8(chunk).expect("ascii");
        harness.key_text(s);
        let step = harness.step();
        assert_eq!(step.visits.lane(BUILD), 0, "typing must run 0 Builds");
        assert_eq!(
            step.visits.lane(MEASURE),
            0,
            "a field keeps its box: typing must run 0 Measure visits anywhere in RA0"
        );
        assert_eq!(
            step.visits.lane(PLACE),
            0,
            "a field keeps its box: typing must run 0 Place visits anywhere in RA0"
        );
    }
    assert_eq!(snapshot(harness.core_mut(), handles).name.text(), payload);

    // Also type 120 characters into Note after Tab: still 0 Build / Measure / Place!
    harness.key_named(NamedKey::Tab, Modifiers::NONE);
    harness.step();
    for chunk in payload.as_bytes().chunks(15) {
        let s = std::str::from_utf8(chunk).expect("ascii");
        harness.key_text(s);
        let step = harness.step();
        assert_eq!(step.visits.lane(BUILD), 0);
        assert_eq!(step.visits.lane(MEASURE), 0);
        assert_eq!(step.visits.lane(PLACE), 0);
    }
    assert_eq!(snapshot(harness.core_mut(), handles).note.text(), payload);

    let after_rects: BTreeMap<NodeId, [f32; 4]> = collect_window_rects(&harness)
        .into_iter()
        .map(|(id, _, _, r)| (id, [r.x0, r.y0, r.x1, r.y1]))
        .collect();
    assert_eq!(
        after_rects, baseline_rects,
        "typing 120 chars into both fields must not move or resize any node"
    );

    // Counter increment crossing 1 -> 2 digits (`Count: 9` -> `Count: 10`) stays
    // inside its fixed SizedBox: 0 Build, and no neighbour rect changes.
    let (ix, iy) = w.inc_btn.1.center();
    for _ in 0..12 {
        harness.pointer_click(ix, iy);
        let step = harness.step();
        assert_eq!(step.visits.lane(BUILD), 0);
    }
    let after_counter: BTreeMap<NodeId, [f32; 4]> = collect_window_rects(&harness)
        .into_iter()
        .map(|(id, _, _, r)| (id, [r.x0, r.y0, r.x1, r.y1]))
        .collect();
    assert_eq!(
        after_counter[&w.scroll_vp.0], baseline_rects[&w.scroll_vp.0],
        "counter growth must never shift sibling panels"
    );
    assert_eq!(
        after_counter[&w.name_field.0], baseline_rects[&w.name_field.0],
        "counter growth must never shift form fields"
    );
}

#[derive(Default)]
struct DriverStats {
    clicks: u32,
    wheel_lines: u32,
    wheel_pixels: u32,
    momentum: u32,
    typed: u32,
    edits: u32,
    tabs: u32,
    submits: u32,
    resizes: u32,
    full_deltas: u64,
    non_full_deltas: u64,
}

fn next_u64(rng: &mut u64) -> u64 {
    let mut x = *rng;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *rng = x;
    x
}

fn assert_incremental_matches_fresh(
    harness: &mut Harness,
    screen: Reference,
    inc_tapped: &Arc<Mutex<Tapped>>,
    checkpoint: usize,
    check_pixels: bool,
) {
    // Move pointer to neutral deck corner to clear transient hover before
    // comparing incremental against a fresh window, and place focus on a
    // deterministic keyboard-traversed slot (`Tab` once to know exact index).
    harness.pointer_move(2.0, 2.0);
    harness.key_named(NamedKey::Tab, Modifiers::NONE);
    harness.step();
    settle_motion(harness);
    if check_pixels {
        assert!(
            harness.wait_for_glyphs(Duration::from_secs(5)),
            "checkpoint {checkpoint}: incremental glyphs failed to land"
        );
    }

    let snap = snapshot(harness.core_mut(), screen);
    let viewport = harness.core().viewport();
    let w = locate_widgets(harness);
    let focus_slot = [w.inc_btn.0, w.name_field.0, w.note_field.0, w.submit_btn.0]
        .iter()
        .position(|&id| Some(id) == harness.core().phases().focused())
        .expect("Tab left focus on one of the 4 controls");

    let mut fresh_env = Env::PANEL
        .with_viewport(viewport)
        .with_max_drawable_px(Some((viewport.width.max(1600), viewport.height.max(1000))));
    if check_pixels {
        fresh_env = fresh_env.with_pixels();
    }
    let (mut fresh, _, _, fresh_tapped) = spawn_app(fresh_env, Some(&snap));
    // Replay the exact same Tab focus count on fresh and park pointer at (2, 2).
    for _ in 0..=focus_slot {
        fresh.key_named(NamedKey::Tab, Modifiers::NONE);
    }
    fresh.pointer_move(2.0, 2.0);
    fresh.step();
    settle_motion(&mut fresh);
    if check_pixels {
        assert!(
            fresh.wait_for_glyphs(Duration::from_secs(5)),
            "checkpoint {checkpoint}: fresh glyphs failed to land"
        );
    }

    let inc_drawn = inc_tapped
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drawn
        .clone();
    let fresh_drawn = fresh_tapped
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drawn
        .clone();
    if let Err(err) = inc_drawn.check_equivalent(&fresh_drawn) {
        panic!("checkpoint {checkpoint}: incremental Drawn != fresh Drawn: {err}");
    }
    if check_pixels {
        let inc_px = harness.pixels();
        let fresh_px = fresh.pixels();
        assert_eq!(
            inc_px.len(),
            fresh_px.len(),
            "checkpoint {checkpoint}: pixel buffer size mismatch"
        );
        assert!(
            inc_px == fresh_px,
            "checkpoint {checkpoint}: incremental pixels != fresh pixels at {}x{}@{}x",
            viewport.width,
            viewport.height,
            viewport.scale
        );
    }
}

/// Dispatch one scripted op and return whether it resized the window.
fn dispatch_random_op(
    harness: &Harness,
    w: ScreenWidgets,
    rng: &mut u64,
    seq_id: &mut u64,
    allow_resize: bool,
    stats: &mut DriverStats,
) -> bool {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 -./";
    const SIZES: [(u32, u32); 5] = [
        (960, 640),
        (1040, 700),
        (1080, 720),
        (1120, 740),
        (1280, 800),
    ];

    let (ix, iy) = w.inc_btn.1.center();
    let (bx, by) = w.submit_btn.1.center();
    let (vx, vy) = w.scroll_vp.1.center();
    let pick = next_u64(rng) % 1000;
    if allow_resize && pick < 3 {
        let (rw, rh) = SIZES[(next_u64(rng) as usize) % SIZES.len()];
        harness.resize(rw, rh);
        stats.resizes += 1;
        return true;
    }
    match pick % 100 {
        0..=14 => {
            harness.pointer_click(ix, iy);
            stats.clicks += 1;
        }
        15..=22 => {
            let dy = if (next_u64(rng) & 1) == 0 { -2.0 } else { 1.5 };
            harness.pointer_move(vx, vy);
            harness.wheel_lines(vx, vy, 0.0, dy);
            stats.wheel_lines += 1;
        }
        23..=30 => {
            let dy = ((next_u64(rng) % 90) as f64 - 45.0) + 0.25;
            harness.pointer_move(vx, vy);
            harness.wheel_pixels(vx, vy, 0.0, dy);
            stats.wheel_pixels += 1;
        }
        31..=38 => {
            let dir = if (next_u64(rng) & 1) == 0 { -1.0 } else { 1.0 };
            harness.pointer_move(vx, vy);
            harness.wheel_sequence(
                *seq_id,
                vx,
                vy,
                &[(0.0, 16.5 * dir as f32)],
                &[(0.0, 9.25 * dir), (0.0, 4.5 * dir)],
            );
            *seq_id += 1;
            stats.momentum += 1;
        }
        39..=66 => {
            let ch = ALPHABET[(next_u64(rng) as usize) % ALPHABET.len()] as char;
            harness.key_char(ch, Modifiers::NONE);
            stats.typed += 1;
        }
        67..=83 => {
            match next_u64(rng) % 9 {
                0 => harness.key_named(NamedKey::Backspace, Modifiers::NONE),
                1 => harness.key_named(NamedKey::Delete, Modifiers::NONE),
                2 => harness.key_named(NamedKey::ArrowLeft, Modifiers::NONE),
                3 => harness.key_named(NamedKey::ArrowRight, Modifiers::NONE),
                4 => harness.key_named(NamedKey::ArrowLeft, Modifiers::SHIFT),
                5 => harness.key_named(NamedKey::ArrowRight, Modifiers::SHIFT),
                6 => harness.key_named(NamedKey::Home, Modifiers::NONE),
                7 => harness.key_named(NamedKey::End, Modifiers::NONE),
                _ => harness.key_char('a', Modifiers::SUPER),
            }
            stats.edits += 1;
        }
        84..=93 => {
            let mods = if next_u64(rng).is_multiple_of(3) {
                Modifiers::SHIFT
            } else {
                Modifiers::NONE
            };
            harness.key_named(NamedKey::Tab, mods);
            stats.tabs += 1;
        }
        _ => {
            stats.submits += 1;
            if (next_u64(rng) & 1) == 0 {
                harness.key_named(NamedKey::Enter, Modifiers::NONE);
            } else {
                harness.pointer_click(bx, by);
            }
        }
    }
    false
}

#[test]
fn scripted_100k_ops_incremental_equals_fresh() {
    const TOTAL_OPS: usize = 100_000;
    const DRAWN_CHECKPOINT: usize = 1_000;
    const PIXEL_CHECKPOINT: usize = 25_000;
    // Hold out resizes for >= 16 non-resize frames (at max 3 ops/frame => 48 ops)
    // before every checkpoint so checkpoints validate long incremental streaks.
    const RESIZE_HOLDOUT_OPS: usize = 48;

    let _guard = glyph_lock();
    let fonts = fonts_for(&app());
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 1080,
            height: 720,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((1600, 1000)))
        .with_pixels();
    let (mut harness, handles, _, inc_tapped) = spawn_app(env, None);
    assert!(harness.start_glyphs(&fonts), "start shared glyph worker");
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));
    let _ = inc_tapped
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();

    let mut rng: u64 = 0x51a7_c0de_f00d_2026;
    let mut seq_id: u64 = 1;
    let mut stats = DriverStats::default();
    let mut ops_done: usize = 0;
    let mut next_checkpoint: usize = DRAWN_CHECKPOINT;
    let mut widgets = locate_widgets(&harness);
    let mut frames_since_resize: u32 = 0;

    while ops_done < TOTAL_OPS {
        let batch_ops = 1 + (next_u64(&mut rng) % 3) as usize;
        let remaining = next_checkpoint - ops_done;
        let step_ops = batch_ops.min(remaining);
        let allow_resize = remaining > RESIZE_HOLDOUT_OPS;
        let mut resized = false;
        for _ in 0..step_ops {
            if dispatch_random_op(
                &harness,
                widgets,
                &mut rng,
                &mut seq_id,
                allow_resize && !resized,
                &mut stats,
            ) {
                resized = true;
            }
            ops_done += 1;
        }
        harness.step();
        if resized {
            widgets = locate_widgets(&harness);
            frames_since_resize = 0;
        } else {
            frames_since_resize += 1;
        }

        if ops_done == next_checkpoint {
            assert!(
                frames_since_resize >= 16,
                "checkpoint {ops_done}: expected >= 16 non-resize frames before checkpoint, \
                 got {frames_since_resize}"
            );
            let lasts = inc_tapped
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            for l in &lasts {
                if l.full {
                    stats.full_deltas += 1;
                } else if !l.empty {
                    stats.non_full_deltas += 1;
                }
            }
            assert!(
                lasts.iter().rev().take(8).all(|l| !l.full),
                "checkpoint {ops_done}: trailing frames before checkpoint must be non-FULL"
            );
            let check_pixels = ops_done.is_multiple_of(PIXEL_CHECKPOINT);
            assert_incremental_matches_fresh(
                &mut harness,
                handles,
                &inc_tapped,
                ops_done,
                check_pixels,
            );
            let _ = inc_tapped
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            next_checkpoint += DRAWN_CHECKPOINT;
        }
    }

    assert_eq!(ops_done, TOTAL_OPS);
    assert!(stats.clicks > 5_000 && stats.wheel_lines > 4_000 && stats.wheel_pixels > 4_000);
    assert!(stats.momentum > 4_000 && stats.typed > 15_000 && stats.edits > 8_000);
    assert!(stats.tabs > 4_000 && stats.submits > 2_000 && stats.resizes >= 150);
    assert!(
        stats.non_full_deltas > stats.full_deltas.saturating_mul(20),
        "non-FULL deltas must dominate: non_full={} full={}",
        stats.non_full_deltas,
        stats.full_deltas
    );
    let dmg = harness
        .core()
        .drawing()
        .expect("drawing attached")
        .renderer()
        .counters()
        .damage;
    assert!(
        dmg.partial_frames > dmg.full_frames,
        "partial damaged draws must dominate full draws: {dmg:?}"
    );
    let final_snap = snapshot(harness.core_mut(), handles);
    assert!(final_snap.count > 5_000, "counter must have advanced");
    assert!(final_snap.submissions > 500, "form must have submitted");
}

fn check_scroll_clip_at_scale(scale: f32) {
    let _guard = glyph_lock();
    let fonts = fonts_for(&app());
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "scale is 1.0 or 2.0"
    )]
    let (width, height) = ((1000.0 * scale) as u32, (640.0 * scale) as u32);
    let env = Env::PANEL
        .with_viewport(Viewport {
            width,
            height,
            scale,
        })
        .with_max_drawable_px(Some((width, height)))
        .with_pixels();
    let (mut harness, handles, _, inc_tapped) = spawn_app(env, None);
    assert!(harness.start_glyphs(&fonts));
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));

    let w = locate_widgets(&harness);
    let vp = w.scroll_vp.1;
    let baseline = harness.pixels();

    // Scroll by straddling fractional offsets so label glyphs intersect both
    // the top and bottom edges of the Scroll viewport.
    let (vx, vy) = vp.center();
    for scroll_dy in [-213.5_f64, -4_597.75_f64] {
        harness.pointer_move(vx, vy);
        harness.wheel_pixels(vx, vy, 0.0, scroll_dy);
        assert!(harness.step().frames >= 1);
        harness.pointer_move(2.0, 2.0);
        harness.step();
        assert!(harness.wait_for_glyphs(Duration::from_secs(5)));

        let scrolled = harness.pixels();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "viewport coordinates are positive finite points"
        )]
        let (x0, y0, x1, y1) = (
            (vp.x0 * scale).floor().max(0.0) as u32,
            (vp.y0 * scale).floor().max(0.0) as u32,
            (vp.x1 * scale).ceil().min(width as f32) as u32,
            (vp.y1 * scale).ceil().min(height as f32) as u32,
        );
        let mut outside_diff = 0usize;
        let mut inside_diff = 0usize;
        for py in 0..height {
            for px in 0..width {
                let off = ((py * width + px) * 4) as usize;
                if baseline[off..off + 4] != scrolled[off..off + 4] {
                    if px >= x0 && px < x1 && py >= y0 && py < y1 {
                        inside_diff += 1;
                    } else {
                        outside_diff += 1;
                    }
                }
            }
        }
        assert_eq!(
            outside_diff, 0,
            "scale {scale}x dy {scroll_dy}: {outside_diff} pixels leaked outside scroll viewport \
             [{x0}, {y0}, {x1}, {y1}]"
        );
        assert!(
            inside_diff > 500,
            "scale {scale}x dy {scroll_dy}: expected visible scroll movement inside viewport, \
             got only {inside_diff} changed pixels"
        );

        // Fresh window at exact same scroll offset matches byte-for-byte.
        let snap = snapshot(harness.core_mut(), handles);
        let (mut fresh, _, _, fresh_tapped) = spawn_app(env, Some(&snap));
        fresh.pointer_move(2.0, 2.0);
        fresh.step();
        assert!(fresh.wait_for_glyphs(Duration::from_secs(5)));

        let inc_drawn = inc_tapped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drawn
            .clone();
        let fresh_drawn = fresh_tapped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drawn
            .clone();
        if let Err(err) = inc_drawn.check_equivalent(&fresh_drawn) {
            panic!("scale {scale}x dy {scroll_dy}: Drawn mismatch: {err}");
        }
        assert!(
            scrolled == fresh.pixels(),
            "scale {scale}x dy {scroll_dy}: incremental scrolled pixels != fresh"
        );
    }
}

#[test]
fn scroll_viewport_clips_labels_pixel_exact_at_1x_and_2x() {
    check_scroll_clip_at_scale(1.0);
    check_scroll_clip_at_scale(2.0);
}

#[test]
fn no_blank_window_from_root_alone() {
    let app = app();
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let env = Env::PANEL.with_viewport(Viewport {
        width: 1280,
        height: 800,
        scale: 1.0,
    });
    let harness = Harness::with_options(env, app.options(), |cx| app.setup(cx, Reference::new));
    let w = locate_widgets(&harness);
    let all = collect_window_rects(&harness);
    assert!(
        all.len() > LIST_COUNT as usize * 2,
        "root alone must mount the full screen and all 1,000 keyed rows (got {} nodes)",
        all.len()
    );
    // ScrollFrame -> ScrollPort -> Padding -> Column holding all 1,000 keyed ListRows.
    let nodes = harness.core().phases().nodes();
    let port = nodes
        .children(w.scroll_vp.0)
        .and_then(|c| c.into_iter().next())
        .expect("scroll frame mounts scroll port");
    let padding = nodes
        .children(port)
        .and_then(|c| c.into_iter().next())
        .expect("scroll port mounts padding");
    let rows_parent = nodes
        .children(padding)
        .and_then(|c| c.into_iter().next())
        .expect("padding mounts keyed rows column");
    let row_count = nodes
        .children(rows_parent)
        .expect("rows column mounted")
        .into_iter()
        .count();
    assert_eq!(
        row_count, LIST_COUNT as usize,
        "all 1,000 keyed ListRow children must be mounted"
    );
    let root_body = harness
        .body::<AppRoot<Reference>>(harness.root())
        .expect("root is AppRoot<Reference>");
    assert_ne!(
        root_body.look(),
        Look::BARE,
        "root must carry the installed theme look"
    );
    // The deck: the root's first child, a leaf covering the window.
    let deck = nodes
        .children(harness.root())
        .and_then(|c| c.into_iter().next())
        .expect("the root mounts the deck");
    assert!(
        nodes
            .children(deck)
            .is_none_or(|c| c.into_iter().next().is_none())
    );
    assert_eq!(
        harness.core().phases().rect(deck),
        Some([0.0, 0.0, 1280.0, 800.0])
    );
}
