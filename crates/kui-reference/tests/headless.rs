//! M1 exit proofs for the reference app (`RA0`), driven headless through
//! `kui::testing`:
//! - Exit #2a: `100_000` (`10^5`)-op deterministic scripted driver (counter
//!   clicks, wheel + trackpad momentum over 1,000 labels, Latin typing +
//!   Backspace/Delete/arrows/Home/End/Shift-selection/`Cmd+A`, `Tab`/`Shift+Tab`,
//!   Enter + button submit, and live resizes) proving incremental == fresh on
//!   both `Tapped.drawn` and rendered `Harness::pixels()`.
//! - Exit #2c: idle window does no work initially and after all interactions
//!   (`assert_idle(120)`).
//! - Exit #2d: exact scroll viewport clipping at `1x` and `2x` (`0` exterior
//!   pixel bleed + byte-exact fresh match).
//! - ADR-027 size boundary: typing 120 characters into either `TextField` runs
//!   `0` `Measure` and `0` `Place` visits anywhere in `RA0`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kui::core::node::{NodeFlags, NodeId, NodeKind};
use kui::core::phase::{BUILD, MEASURE, PLACE};
use kui::prelude::*;
use kui::testing::{Env, Harness, Modifiers, NamedKey, Tapped, shared_font_library, tap};
use kui::types::srgb_to_linear;
use kui_reference::{
    AppHandles, AppSnapshot, AppStyles, DECK, WINDOW_SIZE, options, options_with_fonts, root,
    setup, setup_snapshot, snapshot,
};

/// Serialize tests that start the shared GPU device's single glyph raster
/// worker (`Harness::start_glyphs`).
fn glyph_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, Copy)]
struct RectPts {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl RectPts {
    fn center(self) -> (f32, f32) {
        (
            f32::midpoint(self.x0, self.x1),
            f32::midpoint(self.y0, self.y1),
        )
    }
}

#[derive(Debug, Clone, Copy)]
struct ScreenWidgets {
    inc_btn: (NodeId, RectPts),
    symbol_field: (NodeId, RectPts),
    note_field: (NodeId, RectPts),
    submit_btn: (NodeId, RectPts),
    scroll_vp: (NodeId, RectPts),
}

/// Walk the live node tree in tree order and compute each node's window-space
/// rect `[x0, y0, x1, y1]` in logical points.
fn collect_window_rects(harness: &Harness) -> Vec<(NodeId, NodeKind, NodeFlags, RectPts)> {
    let phases = harness.core().phases();
    let nodes = phases.nodes();
    let mut out = Vec::new();
    fn visit(
        phases: &kui::core::phase::Phases,
        id: NodeId,
        parent_origin: [f32; 2],
        out: &mut Vec<(NodeId, NodeKind, NodeFlags, RectPts)>,
    ) {
        let Some(node) = phases.nodes().node(id) else {
            return;
        };
        let [rx, ry, rw, rh] = phases.rect(id).unwrap_or([0.0; 4]);
        let x0 = parent_origin[0] + rx;
        let y0 = parent_origin[1] + ry;
        out.push((
            id,
            node.kind(),
            node.flags(),
            RectPts {
                x0,
                y0,
                x1: x0 + rw,
                y1: y0 + rh,
            },
        ));
        let [ox, oy] = phases.child_offset(id);
        let child_origin = [x0 + ox, y0 + oy];
        if let Some(children) = phases.nodes().children(id) {
            for c in children {
                visit(phases, c, child_origin, out);
            }
        }
    }
    visit(phases, harness.root(), [0.0, 0.0], &mut out);
    assert!(!nodes.is_empty());
    out
}

fn locate_widgets(harness: &Harness) -> ScreenWidgets {
    let all = collect_window_rects(harness);
    let focusables: Vec<(NodeId, RectPts)> = all
        .iter()
        .filter(|(_, _, flags, _)| flags.contains(NodeFlags::FOCUSABLE))
        .map(|&(id, _, _, rect)| (id, rect))
        .collect();
    assert_eq!(
        focusables.len(),
        4,
        "RA0 has exactly 4 focusable controls (Increment, Symbol, Note, Submit)"
    );
    let scroll_vp = all
        .iter()
        .find(|(_, _, flags, _)| flags.contains(NodeFlags::SCROLLS_Y))
        .map(|&(id, _, _, rect)| (id, rect))
        .expect("RA0 has a vertical Scroll viewport");
    ScreenWidgets {
        inc_btn: focusables[0],
        symbol_field: focusables[1],
        note_field: focusables[2],
        submit_btn: focusables[3],
        scroll_vp,
    }
}

fn spawn_app(
    env: Env,
    snap: Option<&AppSnapshot>,
) -> (Harness, AppHandles, AppStyles, Arc<Mutex<Tapped>>) {
    let fonts = shared_font_library();
    let (opts, styles) = options_with_fonts(Arc::clone(&fonts));
    let tapped = Arc::new(Mutex::new(Tapped::default()));
    let mut handles: Option<AppHandles> = None;
    let harness = Harness::tapped_with_setup(
        env.with_background(DECK),
        opts.config,
        root(styles),
        |window| {
            handles = Some(match snap {
                Some(s) => setup_snapshot(window, s),
                None => setup(window),
            });
        },
        tap(&tapped),
    );
    (harness, handles.expect("setup ran"), styles, tapped)
}

#[test]
fn the_window_and_its_clear_are_the_deck() {
    let opts = options();
    assert!(opts.resizable, "M1 window must be resizable");
    assert_eq!(opts.size, WINDOW_SIZE);
    assert_eq!(opts.background, DECK);
    let [r, g, b, _] = DECK.to_f32();
    let deck = [r, g, b].map(|c| f64::from(srgb_to_linear(c)));
    let clear = opts.renderer.clear;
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

    let (sx, sy) = w.symbol_field.1.center();
    harness.pointer_click(sx, sy);
    harness.key_text("NVDA");
    assert!(harness.step().frames >= 1);

    let (vx, vy) = w.scroll_vp.1.center();
    harness.pointer_move(vx, vy);
    harness.wheel_sequence(1, vx, vy, &[(0.0, -48.0)], &[(0.0, -24.0), (0.0, -12.0)]);
    assert!(harness.step().frames >= 1);

    harness.resize(2000, 1300);
    assert!(harness.step().frames >= 1);

    let snap = snapshot(harness.core_mut(), handles);
    assert_eq!(snap.count, 1);
    assert_eq!(snap.symbol.text(), "NVDA");
    assert!(snap.scroll_offset[1] > 80.0);

    // Settled after all interactions: 120 idle refreshes do zero work.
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

#[test]
fn tab_focus_order_editing_and_form_submission() {
    let env = Env::PANEL.with_viewport(Viewport {
        width: 1280,
        height: 800,
        scale: 1.0,
    });
    let (mut harness, handles, _, _) = spawn_app(env, None);
    let w = locate_widgets(&harness);

    // Tab traverses Increment -> Symbol -> Note -> Submit -> Increment.
    let expected = [
        w.inc_btn.0,
        w.symbol_field.0,
        w.note_field.0,
        w.submit_btn.0,
    ];
    for &node in &expected {
        harness.key_named(NamedKey::Tab, Modifiers::NONE);
        harness.step();
        assert_eq!(harness.core().phases().focused(), Some(node));
    }
    harness.key_named(NamedKey::Tab, Modifiers::NONE);
    harness.step();
    assert_eq!(harness.core().phases().focused(), Some(w.inc_btn.0));

    // Shift+Tab walks backward back to Submit -> Note -> Symbol.
    for &node in &[w.submit_btn.0, w.note_field.0, w.symbol_field.0] {
        harness.key_named(NamedKey::Tab, Modifiers::SHIFT);
        harness.step();
        assert_eq!(harness.core().phases().focused(), Some(node));
    }

    // Exercise typing, Home/End, arrows, Shift-selection overwrite, Backspace, Delete, Cmd+A.
    harness.key_text("AAPLX");
    harness.key_named(NamedKey::Backspace, Modifiers::NONE);
    harness.key_named(NamedKey::Home, Modifiers::NONE);
    harness.key_named(NamedKey::ArrowRight, Modifiers::SHIFT);
    harness.key_text("M");
    harness.key_named(NamedKey::End, Modifiers::NONE);
    harness.key_named(NamedKey::ArrowLeft, Modifiers::NONE);
    harness.key_named(NamedKey::Delete, Modifiers::NONE);
    harness.key_text("FT");
    harness.step();
    assert_eq!(snapshot(harness.core_mut(), handles).symbol.text(), "MAPFT");

    harness.key_char('a', Modifiers::SUPER);
    harness.key_text("MSFT");
    harness.step();
    assert_eq!(snapshot(harness.core_mut(), handles).symbol.text(), "MSFT");

    // Tab to Note, type with Shift-selection replace, then submit via Enter.
    harness.key_named(NamedKey::Tab, Modifiers::NONE);
    harness.key_text("Buy 100");
    harness.step();
    assert_eq!(harness.core().phases().focused(), Some(w.note_field.0));
    assert_eq!(snapshot(harness.core_mut(), handles).note.text(), "Buy 100");

    harness.key_named(NamedKey::Enter, Modifiers::NONE);
    harness.step();
    let snap = snapshot(harness.core_mut(), handles);
    assert_eq!(snap.submissions, 1);
    assert_eq!(snap.last_submitted.as_str(), "#1: MSFT / Buy 100");
    assert_eq!(snap.symbol.text(), "");
    assert_eq!(snap.note.text(), "");

    // Second submission via clicking the primary Submit button.
    let (sx, sy) = w.symbol_field.1.center();
    harness.pointer_click(sx, sy);
    harness.key_text("NVDA");
    let (nx, ny) = w.note_field.1.center();
    harness.pointer_click(nx, ny);
    harness.key_text("MKT");
    let (bx, by) = w.submit_btn.1.center();
    harness.pointer_click(bx, by);
    harness.step();
    let snap2 = snapshot(harness.core_mut(), handles);
    assert_eq!(snap2.submissions, 2);
    assert_eq!(snap2.last_submitted.as_str(), "#2: NVDA / MKT");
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

    // Focus Symbol via click and settle so initial layout is committed.
    let (sx, sy) = w.symbol_field.1.center();
    harness.pointer_click(sx, sy);
    harness.step();

    let baseline_rects: BTreeMap<NodeId, [f32; 4]> = collect_window_rects(&harness)
        .into_iter()
        .map(|(id, _, _, r)| (id, [r.x0, r.y0, r.x1, r.y1]))
        .collect();

    // Type 120 characters into Symbol: 0 Build, 0 Measure, 0 Place anywhere in RA0.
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
            "ADR-027 size boundary: typing must run 0 Measure visits anywhere in RA0"
        );
        assert_eq!(
            step.visits.lane(PLACE),
            0,
            "ADR-027 size boundary: typing must run 0 Place visits anywhere in RA0"
        );
    }
    assert_eq!(snapshot(harness.core_mut(), handles).symbol.text(), payload);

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
        after_counter[&w.symbol_field.0], baseline_rects[&w.symbol_field.0],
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
    handles: AppHandles,
    inc_tapped: &Arc<Mutex<Tapped>>,
    checkpoint: usize,
) {
    // Move pointer to neutral deck corner to clear transient hover before
    // comparing incremental against a fresh window, and place focus on a
    // deterministic keyboard-traversed slot (`Tab` once to know exact index).
    harness.pointer_move(2.0, 2.0);
    harness.key_named(NamedKey::Tab, Modifiers::NONE);
    harness.step();
    assert!(
        harness.wait_for_glyphs(Duration::from_secs(5)),
        "checkpoint {checkpoint}: incremental glyphs failed to land"
    );

    let snap = snapshot(harness.core_mut(), handles);
    let viewport = harness.core().viewport();
    let w = locate_widgets(harness);
    let focus_slot = [
        w.inc_btn.0,
        w.symbol_field.0,
        w.note_field.0,
        w.submit_btn.0,
    ]
    .iter()
    .position(|&id| Some(id) == harness.core().phases().focused())
    .expect("Tab left focus on one of the 4 controls");

    let fresh_env = Env::PANEL
        .with_viewport(viewport)
        .with_max_drawable_px(Some((viewport.width.max(1600), viewport.height.max(1000))))
        .with_pixels();
    let (mut fresh, _, _, fresh_tapped) = spawn_app(fresh_env, Some(&snap));
    // Replay the exact same Tab focus count on fresh and park pointer at (2, 2).
    for _ in 0..=focus_slot {
        fresh.key_named(NamedKey::Tab, Modifiers::NONE);
    }
    fresh.pointer_move(2.0, 2.0);
    fresh.step();
    assert!(
        fresh.wait_for_glyphs(Duration::from_secs(5)),
        "checkpoint {checkpoint}: fresh glyphs failed to land"
    );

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

fn dispatch_random_op(
    harness: &Harness,
    w: ScreenWidgets,
    rng: &mut u64,
    seq_id: &mut u64,
    stats: &mut DriverStats,
) -> usize {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 -./";
    const SIZES: [(u32, u32); 5] = [
        (960, 640),
        (1280, 800),
        (1440, 900),
        (1080, 720),
        (1180, 760),
    ];

    let (ix, iy) = w.inc_btn.1.center();
    let (bx, by) = w.submit_btn.1.center();
    let (vx, vy) = w.scroll_vp.1.center();
    match next_u64(rng) % 100 {
        0..=11 => {
            harness.pointer_click(ix, iy);
            stats.clicks += 1;
            3
        }
        12..=23 => {
            let dy = if (next_u64(rng) & 1) == 0 { -2.0 } else { 1.5 };
            harness.pointer_move(vx, vy);
            harness.wheel_lines(vx, vy, 0.0, dy);
            stats.wheel_lines += 1;
            2
        }
        24..=35 => {
            let dy = ((next_u64(rng) % 90) as f64 - 45.0) + 0.25;
            harness.pointer_move(vx, vy);
            harness.wheel_pixels(vx, vy, 0.0, dy);
            stats.wheel_pixels += 1;
            2
        }
        36..=43 => {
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
            7
        }
        44..=67 => {
            let ch = ALPHABET[(next_u64(rng) as usize) % ALPHABET.len()] as char;
            harness.key_char(ch, Modifiers::NONE);
            stats.typed += 1;
            2
        }
        68..=83 => {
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
            2
        }
        84..=92 => {
            let mods = if next_u64(rng).is_multiple_of(3) {
                Modifiers::SHIFT
            } else {
                Modifiers::NONE
            };
            harness.key_named(NamedKey::Tab, mods);
            stats.tabs += 1;
            2
        }
        93..=96 => {
            stats.submits += 1;
            if (next_u64(rng) & 1) == 0 {
                harness.key_named(NamedKey::Enter, Modifiers::NONE);
                2
            } else {
                harness.pointer_click(bx, by);
                3
            }
        }
        _ => {
            let (rw, rh) = SIZES[(next_u64(rng) as usize) % SIZES.len()];
            harness.resize(rw, rh);
            stats.resizes += 1;
            1
        }
    }
}

#[test]
fn scripted_100k_ops_incremental_equals_fresh() {
    const TOTAL_OPS: usize = 100_000;
    // Stay strictly under kui-host's MAX_EVENTS_PER_FRAME (64) per step so no
    // events spill across frames and the bounded channel never fills.
    const MAX_BATCH_EVENTS: usize = 52;

    let _guard = glyph_lock();
    let fonts = shared_font_library();
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 1280,
            height: 800,
            scale: 1.0,
        })
        .with_max_drawable_px(Some((1600, 1000)))
        .with_pixels();
    let (mut harness, handles, _, inc_tapped) = spawn_app(env, None);
    assert!(harness.start_glyphs(&fonts), "start shared glyph worker");
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));

    let mut rng: u64 = 0x51a7_c0de_f00d_2026;
    let mut seq_id: u64 = 1;
    let mut stats = DriverStats::default();
    let mut ops_done: usize = 0;
    let mut next_checkpoint: usize = 25_000;

    while ops_done < TOTAL_OPS {
        let w = locate_widgets(&harness);
        let mut batch_events: usize = 0;

        while ops_done < TOTAL_OPS && ops_done < next_checkpoint && batch_events < MAX_BATCH_EVENTS
        {
            batch_events += dispatch_random_op(&harness, w, &mut rng, &mut seq_id, &mut stats);
            ops_done += 1;
        }
        harness.step();

        if ops_done == next_checkpoint {
            assert_incremental_matches_fresh(&mut harness, handles, &inc_tapped, ops_done);
            next_checkpoint += 25_000;
        }
    }

    assert_eq!(ops_done, TOTAL_OPS);
    assert!(stats.clicks > 1_000 && stats.wheel_lines > 1_000 && stats.wheel_pixels > 1_000);
    assert!(stats.momentum > 500 && stats.typed > 5_000 && stats.edits > 2_000);
    assert!(stats.tabs > 1_000 && stats.submits > 500 && stats.resizes > 200);
    let final_snap = snapshot(harness.core_mut(), handles);
    assert!(final_snap.count > 1_000, "counter must have advanced");
    assert!(final_snap.submissions > 100, "form must have submitted");
}

fn check_scroll_clip_at_scale(scale: f32) {
    let _guard = glyph_lock();
    let fonts = shared_font_library();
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
