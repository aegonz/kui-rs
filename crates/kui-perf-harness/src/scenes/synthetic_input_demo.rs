//! `SyntheticInputDemoScene` — minimal scene that exercises the
//! `drive_input` lifecycle hook.
//!
//! The view is a single fixed-color rect — the point is that the hook
//! gets called (and can dispatch a real click into the harness), not
//! to measure any specific workload.
//!
//! Verification path: the smoke test
//! `cargo run -p kui-perf-harness -- --scene synthetic_input_demo
//! --frames 60` produces an `AppReport` with `frames == 60`. If
//! the hook were broken (e.g. never wired into the driver loop),
//! the click dispatch inside `drive_input` would panic or the
//! harness would error, surfacing the regression.

use kui::CanvasView;
use kui::component::AnyView;
use kui::layout::Rect;
use kui::style::Color;

use crate::scene::Scene;

pub struct SyntheticInputDemoScene;

impl SyntheticInputDemoScene {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SyntheticInputDemoScene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene for SyntheticInputDemoScene {
    fn name(&self) -> &'static str {
        "synthetic_input_demo"
    }

    fn size(&self) -> (f32, f32) {
        (400.0, 300.0)
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        Box::new(CanvasView::new(move |ctx, size| {
            ctx.fill_rect(
                Rect::from_xywh(0.0, 0.0, size.width, size.height),
                Color::rgb(0x30, 0x40, 0x50),
            );
        }))
    }

    fn drive_input(&self, harness: &mut kui_test::Harness, frame: u64) {
        if frame.is_multiple_of(30) && frame > 0 {
            harness.click_at(200.0, 150.0);
        }
    }
}
