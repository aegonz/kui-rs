//! M1 Exit #2b: zero steady-frame allocations in `RA0` across hover, `Tab`
//! focus cycling, counter clicks over seen strings, monotonic full-list wheel
//! and trackpad momentum scroll across all 1,000 labels, live window resize
//! sweeps (`R4-3` + `RA0`), and typing/editing already-shaped strings in
//! pre-reserved capacity (`F-205a`), plus an in-frame planted allocation
//! positive control and unseen-string shape-miss reporting.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{locate_widgets, snapshot};
use kui::prelude::*;
use kui::testing::{
    ALLOC_WARM_UP, AllocRegion, Counting, Env, Harness, Modifiers, NamedKey, Snapshot,
    counting_allocator, shared_font_library,
};
use kui_reference::{AppHandles, DECK, format_count, options_with_fonts, root, setup};

#[global_allocator]
static ALLOC: Counting = counting_allocator();

fn app_and_own(counts: Snapshot) -> (u64, u64) {
    (
        counts.region(AllocRegion::None as usize).allocs,
        counts.region(AllocRegion::Own as usize).allocs,
    )
}

#[test]
fn steady_hover_tab_counter_scroll_typing_and_live_resize_allocate_nothing() {
    let fonts = shared_font_library();
    let (opts, styles) = options_with_fonts(Arc::clone(&fonts));
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 1600,
            height: 1000,
            scale: 2.0,
        })
        .with_max_drawable_px(Some((2560, 1600)))
        .with_background(DECK)
        .with_pixels();
    let mut handles: Option<AppHandles> = None;
    let mut harness = Harness::with_setup(env, opts.config, root(styles), |window| {
        handles = Some(setup(window));
    });
    let handles = handles.expect("setup ran");
    assert!(harness.start_glyphs(&fonts));
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));

    let w = locate_widgets(&harness);
    let (ix, iy) = w.inc_btn.1.center();
    let (sx, sy) = w.symbol_field.1.center();
    let (nx, ny) = w.note_field.1.center();
    let (bx, by) = w.submit_btn.1.center();
    let (vx, vy) = w.scroll_vp.1.center();

    // 1. Steady hover moves across interactive controls (every tick changes
    // hover state and presents a real frame): 0 app, 0 own.
    let mut hover_i = 0usize;
    let hover_pts = [(ix, iy), (sx, sy), (nx, ny), (bx, by)];
    let presents_before = harness.presents();
    let c_hover = harness.assert_no_allocs(40, |h| {
        let (x, y) = hover_pts[hover_i % hover_pts.len()];
        hover_i += 1;
        h.pointer_move(x, y);
    });
    assert_eq!(app_and_own(c_hover), (0, 0));
    assert!(
        harness.presents() - presents_before >= 40,
        "hover arm must present real frames"
    );

    // 2. Steady Tab / Shift+Tab focus cycling: 0 app, 0 own.
    let mut tab_i = 0usize;
    let presents_before = harness.presents();
    let c_tab = harness.assert_no_allocs(32, |h| {
        let mods = if tab_i.is_multiple_of(5) {
            Modifiers::SHIFT
        } else {
            Modifiers::NONE
        };
        tab_i += 1;
        h.key_named(NamedKey::Tab, mods);
    });
    assert_eq!(app_and_own(c_tab), (0, 0));
    assert!(
        harness.presents() - presents_before >= 32,
        "Tab arm must present real frames"
    );

    // 3. Steady counter clicks over seen strings ("Count: 0..=48"): 0 app, 0 own.
    for _ in 0..48 {
        harness.pointer_click(ix, iy);
        harness.step();
    }
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));
    harness.edit(|lease| {
        let _ = lease.update(handles.app, |app, marks| {
            let _ = app.count.set(marks, 0);
            let _ = app.count_text.set(marks, format_count(0));
        });
    });
    harness.step();
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));
    let presents_before = harness.presents();
    let c_count = harness.assert_no_allocs(24, |h| {
        h.pointer_click(ix, iy);
    });
    assert_eq!(app_and_own(c_count), (0, 0));
    assert!(
        harness.presents() - presents_before >= 24,
        "counter arm must present real frames"
    );
    assert!(snapshot(harness.core_mut(), handles).count >= 24);

    assert_monotonic_scroll_allocs(&mut harness, handles, vx, vy);
    assert_resize_and_typing_allocs(&mut harness, handles);
}

fn assert_monotonic_scroll_allocs(harness: &mut Harness, handles: AppHandles, vx: f32, vy: f32) {
    // Uncounted full-list warm-up pass scrolling all the way to the bottom of
    // the 1,000 labels to discover exact max_y and settle every raster/buffer,
    // then returning cleanly to 0 before the counted monotonic sweep.
    harness.pointer_move(vx, vy);
    harness.step();
    let mut prev_y = -1.0_f32;
    loop {
        harness.wheel_pixels(vx, vy, 0.0, -1_200.0);
        harness.step();
        let cur_y = snapshot(harness.core_mut(), handles).scroll_offset[1];
        if (cur_y - prev_y).abs() < 1e-3 {
            break;
        }
        prev_y = cur_y;
    }
    let max_y = f64::from(prev_y);
    assert!(
        max_y > 18_000.0,
        "1,000-label list should span > 18,000 pt (got {max_y})"
    );
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));

    harness.edit(|lease| {
        ScrollState::set_offset(lease, handles.scroll, 0.0, 0.0);
    });
    harness.step();
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));

    // 4. Counted monotonic sweep across the 1,000 labels (alternating wheel
    // pixels + trackpad momentum, strictly downward): 0 app, 0 own, >= 48
    // presented frames, and > 14,000 pt monotonic scroll advance!
    const SCROLL_TICKS: u32 = 48;
    let total_ticks = f64::from(ALLOC_WARM_UP + SCROLL_TICKS);
    let step_dy = (max_y * 0.94) / total_ticks;
    let mut scroll_i = 0u64;
    let presents_before = harness.presents();
    let offset_before = snapshot(harness.core_mut(), handles).scroll_offset[1];
    let c_scroll = harness.assert_no_allocs(SCROLL_TICKS, |h| {
        if scroll_i.is_multiple_of(3) {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "step_dy is ~300 pt, exact in f32"
            )]
            let direct_dy = -(step_dy * 0.5) as f32;
            h.wheel_sequence(
                100 + scroll_i,
                vx,
                vy,
                &[(0.0, direct_dy)],
                &[(0.0, -step_dy * 0.3), (0.0, -step_dy * 0.2)],
            );
        } else {
            h.wheel_pixels(vx, vy, 0.0, -step_dy);
        }
        scroll_i += 1;
    });
    let offset_after = snapshot(harness.core_mut(), handles).scroll_offset[1];
    assert_eq!(app_and_own(c_scroll), (0, 0));
    assert!(
        harness.presents() - presents_before >= u64::from(SCROLL_TICKS),
        "scroll arm must present real frames"
    );
    assert!(
        f64::from(offset_after - offset_before) > 15_000.0,
        "monotonic scroll sweep must traverse the 1,000-row list (advanced {} pt)",
        offset_after - offset_before
    );
}

fn assert_resize_and_typing_allocs(harness: &mut Harness, handles: AppHandles) {
    // 5. Steady live window resize sweep within max_drawable_px (R4-3 + RA0):
    // 0 app, 0 own, 0 backing texture reallocations!
    let resize_steps: [(u32, u32); 6] = [
        (1400, 900),
        (1800, 1100),
        (2200, 1400),
        (1600, 1000),
        (2400, 1500),
        (1500, 960),
    ];
    let mut r_i = 0usize;
    let presents_before = harness.presents();
    let c_resize = harness.assert_no_allocs(36, |h| {
        let (rw, rh) = resize_steps[r_i % resize_steps.len()];
        r_i += 1;
        h.resize(rw, rh);
    });
    assert_eq!(app_and_own(c_resize), (0, 0));
    assert!(
        harness.presents() - presents_before >= 36,
        "resize arm must present real frames"
    );
    assert_eq!(
        harness
            .core()
            .drawing()
            .expect("drawing")
            .target_reallocations(),
        0,
        "live resize within max_drawable_px must never reallocate the retained target"
    );

    // 6. Steady typing/editing over already-shaped strings in pre-reserved
    // capacity (F-205a): warm "AAPL" & "AAP", then alternate Backspace + 'L'.
    let w_now = locate_widgets(harness);
    let (fx, fy) = w_now.symbol_field.1.center();
    harness.pointer_click(fx, fy);
    harness.key_text("AAPL");
    harness.step();
    harness.key_named(NamedKey::Backspace, Modifiers::NONE);
    harness.step();
    harness.key_char('L', Modifiers::NONE);
    harness.step();
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));

    let mut edit_i = 0usize;
    let presents_before = harness.presents();
    let c_typing = harness.assert_no_allocs(32, |h| {
        if edit_i.is_multiple_of(2) {
            h.key_named(NamedKey::Backspace, Modifiers::NONE);
        } else {
            h.key_char('L', Modifiers::NONE);
        }
        edit_i += 1;
    });
    assert_eq!(app_and_own(c_typing), (0, 0));
    assert!(
        harness.presents() - presents_before >= 32,
        "typing arm must present real frames"
    );

    // 7. First-time unseen string: report shape-miss allocation count without
    // making a fragile `> 0` assertion if future text caches reuse scratch.
    let before_unseen = Snapshot::now();
    harness.key_text("ZQ9!");
    let unseen_step = harness.step();
    let unseen_counts = Snapshot::now().since(before_unseen);
    assert!(unseen_step.builds >= 1);
    let (unseen_app, unseen_own) = app_and_own(unseen_counts);
    eprintln!("unseen string 'AAPLZQ9!' allocs: app={unseen_app} own={unseen_own}");
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));
    assert_eq!(
        snapshot(harness.core_mut(), handles).symbol.text(),
        "AAPLZQ9!"
    );

    // 8. In-frame planted-allocation positive control: proves `Counting` +
    // `assert_no_allocs` catches a heap allocation inside a frame tick!
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut tick_i = 0u32;
        let _ = harness.assert_no_allocs(2, |h| {
            if tick_i >= ALLOC_WARM_UP {
                drop(std::hint::black_box(Box::new(42_u64)));
            }
            tick_i += 1;
            h.key_named(NamedKey::Tab, Modifiers::NONE);
        });
    }));
    assert!(
        caught.is_err(),
        "in-frame planted allocation must fail assert_no_allocs"
    );
}
