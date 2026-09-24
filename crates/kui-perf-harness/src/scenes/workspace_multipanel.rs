//! `WorkspaceMultipanelScene` — a "busy workspace" gate: a deep view tree of
//! many chart panels where **only one panel is live and the rest are static**,
//! plus static chrome (top bar, scrub strip).
//!
//! This is the workload the existing single-`CanvasView` scenes
//! (`chart_grid_stress`, `realistic_dashboard`) cannot represent: a real tree
//! with thousands of primitives spread across independent panels, where a
//! single localized change (one chart replaying / one crosshair moving) should
//! cost O(changed), not O(total). It is the gate for the audit's biggest lever
//! — **paint-gating the default collect walk** — and the closest headless proxy
//! for the profiled multi-panel app (the 11ms/frame case).
//!
//! Today the default render/collect walk re-emits and re-clones EVERY panel's
//! primitives every frame regardless of `needs_paint`, so this scene's
//! `render_cpu` and `allocs/frame` scale with the TOTAL panel count even though
//! 11 of 12 panels never change. After the collect walk learns to skip clean
//! subtrees, those numbers should collapse toward the single live panel. Run:
//!   offscreen (CPU-phase gate):  --scene workspace_multipanel
//!   on-screen  (absolute budget): --scene workspace_multipanel --mode windowed

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kui::component::{AnyView, View};
use kui::composites::reactive_text;
use kui::layout::{Point, Size};
use kui::render::RenderContext;
use kui::state::Observable;
use kui::style::{Color, Stroke};
use kui::{
    CanvasView, HStack, LayoutModifiers, RectView, Spacer, TextView, VStack, VisualModifiers,
};

use crate::scene::Scene;
use crate::scenes::single_chart_crosshair::draw_candles;

const COLS: usize = 4;

/// Minimal OHLC payload for the one live panel's paint-only readout.
#[derive(Clone, Default, PartialEq)]
struct Ohlc {
    o: f64,
    h: f64,
    l: f64,
    c: f64,
}

pub struct WorkspaceMultipanelScene {
    /// Live candle phase for the single active panel, peeked by its canvas —
    /// no subscription, so it never dirties the tree structurally.
    live_phase: Arc<AtomicU64>,
    /// Paint-only OHLC readout for the active panel.
    live_ohlc: Observable<Ohlc>,
    /// Paint-only top-bar clock.
    clock: Observable<u64>,
    size: (f32, f32),
}

impl WorkspaceMultipanelScene {
    pub fn new() -> Self {
        Self {
            live_phase: Arc::new(AtomicU64::new(0)),
            live_ohlc: Observable::new(Ohlc::default()),
            clock: Observable::new(0),
            size: (1920.0, 1080.0),
        }
    }
}

impl Default for WorkspaceMultipanelScene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene for WorkspaceMultipanelScene {
    fn name(&self) -> &'static str {
        "workspace_multipanel"
    }

    fn size(&self) -> (f32, f32) {
        self.size
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let live_phase = Arc::clone(&self.live_phase);
        let live_ohlc = self.live_ohlc.clone();
        let clock = self.clock.clone();

        // Top bar: static labels + a paint-only clock.
        let top_bar = HStack::new((
            TextView::new("WORKSPACE 1")
                .font_size(13.0)
                .color(Color::rgb(0xcd, 0xd6, 0xf4)),
            Spacer::min(16.0),
            reactive_text(clock, |ms: &u64| {
                format!("{:02}:{:02}:{:02}", ms / 3600 % 24, ms / 60 % 60, ms % 60)
            })
            .color_fn(|_| Color::rgb(0xf9, 0xe2, 0xaf))
            .candidates(vec![Cow::Borrowed("23:59:59")]),
        ))
        .spacing(10.0)
        .padding(8.0)
        .background(RectView::new().fill(Color::rgb(0x18, 0x18, 0x25)));

        // 3x4 grid: only row 0 col 0 is LIVE; the other 11 panels are STATIC
        // (built once, never re-marked dirty — a correct paint-gated collect
        // must skip them). Heterogeneous tuples avoid any dynamic-list plumbing.
        let row0 = HStack::new((
            live_panel(&live_phase, &live_ohlc),
            static_panel(1),
            static_panel(2),
            static_panel(3),
        ))
        .spacing(6.0)
        .fill_width()
        .fill_height();
        let row1 = HStack::new((
            static_panel(4),
            static_panel(5),
            static_panel(6),
            static_panel(7),
        ))
        .spacing(6.0)
        .fill_width()
        .fill_height();
        let row2 = HStack::new((
            static_panel(8),
            static_panel(9),
            static_panel(10),
            static_panel(11),
        ))
        .spacing(6.0)
        .fill_width()
        .fill_height();
        let grid = VStack::new((row0, row1, row2))
            .spacing(6.0)
            .fill_width()
            .fill_height();

        // Bottom scrub strip: a dense static tick canvas (mirrors the replay
        // timeline's hundreds of primitives that re-collect every frame today).
        let scrub = CanvasView::new(draw_scrub).fill_width().frame_height(48.0);

        let root = VStack::new((top_bar, grid, scrub))
            .spacing(6.0)
            .padding(8.0)
            .background(RectView::new().fill(Color::rgb(0x0e, 0x0e, 0x16)));
        Box::new(root)
    }

    fn tick(&self, frame: u64) {
        // Only the ONE live panel changes per frame — paint-only.
        self.live_phase.store(frame, Ordering::Relaxed);
        let base = 737.0 + (frame as f64 * 0.013).sin() * 1.5;
        self.live_ohlc.set(Ohlc {
            o: base,
            h: base + 0.21,
            l: base - 0.18,
            c: base + (frame as f64 * 0.05).cos() * 0.1,
        });
        self.clock.set(34_200 + frame / 60);
    }

    fn drive_input(&self, harness: &mut kui_test::Harness, frame: u64) {
        // Crosshair sweeps across the live panel (top-left quadrant).
        let (w, h) = self.size;
        let x = 40.0 + (frame % 400) as f32 / 400.0 * (w / COLS as f32 - 80.0);
        harness.move_mouse(x, h * 0.25);
    }
}

/// The single LIVE panel: animating candles (peeked atomic) + a paint-only OHLC
/// readout in the toolbar.
fn live_panel(phase: &Arc<AtomicU64>, ohlc: &Observable<Ohlc>) -> impl View + use<> {
    let phase = Arc::clone(phase);
    let toolbar = HStack::new((
        TextView::new("SPY 1m")
            .font_size(11.0)
            .color(Color::rgb(0xa6, 0xe3, 0xa1)),
        Spacer::min(6.0),
        ohlc_cell(ohlc, "O", |r| r.o),
        ohlc_cell(ohlc, "H", |r| r.h),
        ohlc_cell(ohlc, "L", |r| r.l),
        ohlc_cell(ohlc, "C", |r| r.c),
    ))
    .spacing(8.0)
    .padding(6.0);

    let chart = CanvasView::new(move |ctx, size| {
        draw_candles(ctx, size, phase.load(Ordering::Relaxed));
    })
    .fill_width()
    .fill_height();

    VStack::new((toolbar, chart))
        .spacing(4.0)
        .fill_width()
        .fill_height()
        .background(RectView::new().fill(Color::rgb(0x14, 0x1b, 0x26)))
}

/// A STATIC panel: a fixed candle series + static labels. Built once, never
/// re-marked dirty, so a paint-gated collect must be able to skip it entirely.
fn static_panel(idx: usize) -> impl View + use<> {
    let fixed_phase = (idx as u64) * 37;
    let toolbar = HStack::new((
        TextView::new(format!("SYM{idx}"))
            .font_size(11.0)
            .color(Color::rgb(0x6c, 0x70, 0x86)),
        Spacer::min(6.0),
        TextView::new("737.00")
            .font_size(11.0)
            .color(Color::rgb(0xcd, 0xd6, 0xf4)),
    ))
    .spacing(8.0)
    .padding(6.0);

    let chart = CanvasView::new(move |ctx, size| {
        draw_candles(ctx, size, fixed_phase);
    })
    .fill_width()
    .fill_height();

    VStack::new((toolbar, chart))
        .spacing(4.0)
        .fill_width()
        .fill_height()
        .background(RectView::new().fill(Color::rgb(0x12, 0x14, 0x1e)))
}

/// One labeled OHLC cell — paint-only value bound to the live readout.
fn ohlc_cell(
    obs: &Observable<Ohlc>,
    label: &'static str,
    field: fn(&Ohlc) -> f64,
) -> impl View + use<> {
    HStack::new((
        TextView::new(label)
            .font_size(10.0)
            .color(Color::rgb(0x6c, 0x70, 0x86)),
        reactive_text(obs.clone(), move |r: &Ohlc| format!("{:.2}", field(r)))
            .color_fn(|_| Color::rgb(0xcd, 0xd6, 0xf4))
            .candidates(vec![Cow::Borrowed("99999.99")]),
    ))
    .spacing(3.0)
}

/// Dense static scrub-timeline strip: hundreds of colored ticks, like the
/// replay timeline. Static, but re-collected every frame under the current
/// ungated walk.
fn draw_scrub(ctx: &mut RenderContext, size: Size) {
    let n = 400usize;
    let step = (size.width / n as f32).max(0.5);
    for i in 0..n {
        let x = i as f32 * step;
        let up = (i * 7) % 3 != 0;
        let color = if up {
            Color::rgb(0xa6, 0xe3, 0xa1)
        } else {
            Color::rgb(0xf3, 0x8b, 0xa8)
        };
        let h = 6.0 + ((i * 13) % 30) as f32;
        ctx.draw_line(
            Point::new(x, size.height - h),
            Point::new(x, size.height),
            Stroke::new(color, 1.0),
        );
    }
}
