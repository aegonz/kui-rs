//! M1 Exit #2b: zero steady-frame allocations in `RA0` across hover, `Tab`
//! focus cycling, counter clicks over seen strings, wheel + trackpad momentum
//! scroll over the 1,000 labels, live window resize sweeps (`R4-3` + `RA0`),
//! and typing/editing already-shaped strings in pre-reserved capacity (`F-205a`),
//! plus a planted allocation control and unseen-string shape-miss reporting.

use std::sync::Arc;
use std::time::Duration;

use kui::core::node::{NodeFlags, NodeId};
use kui::prelude::*;
use kui::testing::{
    AllocRegion, Counting, Env, Harness, Modifiers, NamedKey, Snapshot, counting_allocator,
    shared_font_library,
};
use kui_reference::{AppHandles, DECK, format_count, options_with_fonts, root, setup, snapshot};

#[global_allocator]
static ALLOC: Counting = counting_allocator();

#[derive(Clone, Copy)]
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

struct Widgets {
    inc_btn: RectPts,
    symbol_field: RectPts,
    submit_btn: RectPts,
    scroll_vp: RectPts,
}

fn locate_widgets(harness: &Harness) -> Widgets {
    let phases = harness.core().phases();
    let mut focusables = Vec::new();
    let mut scroll_vp = None;
    fn visit(
        phases: &kui::core::phase::Phases,
        id: NodeId,
        parent_origin: [f32; 2],
        focusables: &mut Vec<RectPts>,
        scroll_vp: &mut Option<RectPts>,
    ) {
        let Some(node) = phases.nodes().node(id) else {
            return;
        };
        let [rx, ry, rw, rh] = phases.rect(id).unwrap_or([0.0; 4]);
        let x0 = parent_origin[0] + rx;
        let y0 = parent_origin[1] + ry;
        let rect = RectPts {
            x0,
            y0,
            x1: x0 + rw,
            y1: y0 + rh,
        };
        if node.flags().contains(NodeFlags::FOCUSABLE) {
            focusables.push(rect);
        }
        if scroll_vp.is_none() && node.flags().contains(NodeFlags::SCROLLS_Y) {
            *scroll_vp = Some(rect);
        }
        let [ox, oy] = phases.child_offset(id);
        let child_origin = [x0 + ox, y0 + oy];
        if let Some(children) = phases.nodes().children(id) {
            for c in children {
                visit(phases, c, child_origin, focusables, scroll_vp);
            }
        }
    }
    visit(
        phases,
        harness.root(),
        [0.0, 0.0],
        &mut focusables,
        &mut scroll_vp,
    );
    assert_eq!(focusables.len(), 4);
    Widgets {
        inc_btn: focusables[0],
        symbol_field: focusables[1],
        submit_btn: focusables[3],
        scroll_vp: scroll_vp.expect("Scroll viewport"),
    }
}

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
    let (ix, iy) = w.inc_btn.center();
    let (sx, sy) = w.symbol_field.center();
    let (bx, by) = w.submit_btn.center();
    let (vx, vy) = w.scroll_vp.center();

    // 1. Steady hover moves across controls & scroll viewport: 0 app, 0 own.
    let mut hover_i = 0usize;
    let hover_pts = [(ix, iy), (sx, sy), (bx, by), (vx, vy), (2.0, 2.0)];
    let c_hover = harness.assert_no_allocs(40, |h| {
        let (x, y) = hover_pts[hover_i % hover_pts.len()];
        hover_i += 1;
        h.pointer_move(x, y);
    });
    assert_eq!(app_and_own(c_hover), (0, 0));

    // 2. Steady Tab / Shift+Tab focus cycling: 0 app, 0 own.
    let mut tab_i = 0usize;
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

    // 3. Steady counter clicks over seen strings ("Count: 0..=48"): 0 app, 0 own.
    // Pre-shape every counter string up to 48 once, then reset count to 0.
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
    let c_count = harness.assert_no_allocs(24, |h| {
        h.pointer_click(ix, iy);
    });
    assert_eq!(app_and_own(c_count), (0, 0));
    assert!(snapshot(harness.core_mut(), handles).count >= 24);

    // 4. Steady wheel + trackpad momentum scroll over the 1,000 labels: 0 app, 0 own.
    harness.pointer_move(vx, vy);
    harness.step();
    let mut scroll_i = 0u64;
    let c_scroll = harness.assert_no_allocs(48, |h| {
        let dir = if scroll_i.is_multiple_of(2) {
            -1.0
        } else {
            1.0
        };
        if scroll_i.is_multiple_of(3) {
            h.wheel_sequence(
                100 + scroll_i,
                vx,
                vy,
                &[(0.0, 24.0 * dir as f32)],
                &[(0.0, 12.5 * dir), (0.0, 6.25 * dir)],
            );
        } else {
            h.wheel_pixels(vx, vy, 0.0, 31.5 * dir);
        }
        scroll_i += 1;
    });
    assert_eq!(app_and_own(c_scroll), (0, 0));

    assert_resize_and_typing_allocs(&mut harness, handles);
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
    let c_resize = harness.assert_no_allocs(36, |h| {
        let (rw, rh) = resize_steps[r_i % resize_steps.len()];
        r_i += 1;
        h.resize(rw, rh);
    });
    assert_eq!(app_and_own(c_resize), (0, 0));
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
    let (fx, fy) = w_now.symbol_field.center();
    harness.pointer_click(fx, fy);
    harness.key_text("AAPL");
    harness.step();
    harness.key_named(NamedKey::Backspace, Modifiers::NONE);
    harness.step();
    harness.key_char('L', Modifiers::NONE);
    harness.step();
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));

    let mut edit_i = 0usize;
    let c_typing = harness.assert_no_allocs(32, |h| {
        if edit_i.is_multiple_of(2) {
            h.key_named(NamedKey::Backspace, Modifiers::NONE);
        } else {
            h.key_char('L', Modifiers::NONE);
        }
        edit_i += 1;
    });
    assert_eq!(app_and_own(c_typing), (0, 0));

    // 7. First-time unseen string: shape miss allocates (counted and reported,
    // not zero), and our planted allocation control confirms Counting is live.
    let before_plant = Snapshot::now();
    drop(std::hint::black_box(Box::new(42_u64)));
    assert_eq!(Snapshot::now().since(before_plant).allocs(), 1);

    let before_unseen = Snapshot::now();
    harness.key_text("ZQ9!");
    let unseen_step = harness.step();
    let unseen_counts = Snapshot::now().since(before_unseen);
    assert!(unseen_step.builds >= 1);
    let (unseen_app, _unseen_own) = app_and_own(unseen_counts);
    assert!(
        unseen_app > 0,
        "first-time unseen string 'AAPLZQ9!' must record its shape-miss allocation(s)"
    );
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));
    assert_eq!(
        snapshot(harness.core_mut(), handles).symbol.text(),
        "AAPLZQ9!"
    );
}
