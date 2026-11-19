//! R1a's quad scenes in the `--scene` registry, drawn by the renderer and
//! timed by the harness: `quads/{1k,145k}/{static,tick}`.
//!
//! Each scene is one [`WindowRenderer`] on its own [`DeviceShared`],
//! drawing [`QuadGrid`] into kui-render's retained target (3024 × 1964,
//! `Bgra8UnormSrgb`, a drawable's byte order; there is no drawable pass
//! yet). The FULL frame is
//! drawn and completed when the scene opens; each measured frame then
//! records its delta (the app's side, counted in no region), runs the
//! completion check, applies the delta, and encodes and submits through
//! [`WindowRenderer::render_full_timed`], whose pass writes the harness's
//! timestamps, which starts the harness's whole-submit bracket right before
//! its submit, and whose submission index the harness waits on. The
//! renderer's own timer is off.
//!
//! - The `cpu frame` row includes the `delta` phase (the app's side), which
//!   R1a's acceptance run leaves out; the phase rows split it.
//! - The device comes from [`DeviceOptions::from_env`], so
//!   `KUI_RENDER_FORCE_NO_TIMESTAMPS` does not reach these scenes.
//! - The harness polls and submits on the raw device, outside
//!   [`DeviceShared`]'s maintain lock. That is safe only because the
//!   renderer and the harness share one thread: a second window thread on
//!   the same device would bring back the race the lock exists for.
//! - The renderer submits itself, so a same-submit resolve has nowhere to
//!   go, and `--resolve same-submit` is refused for these scenes.

use std::sync::Arc;

use kui_records::FrameDelta;
use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, WindowConfig, WindowRenderer};

use super::quads::{self, GridSize, Phase, QuadGrid};
use crate::counters::Region;
use crate::gpu::OpenError;
use crate::harness::{FrameCx, OpenCx, Scene, SceneEntry};

pub static SCENES: &[SceneEntry] = &[
    SceneEntry {
        name: "quads/1k/static",
        about: "R1a's 1,000 flat quads, an empty delta each frame",
        open: |cx| open(cx, GridSize::K1, Phase::Static),
    },
    SceneEntry {
        name: "quads/1k/tick",
        about: "R1a's 1,000 flat quads, 100 single-quad rewrites a frame",
        open: |cx| open(cx, GridSize::K1, Phase::Tick),
    },
    SceneEntry {
        name: "quads/145k/static",
        about: "R1a's 145,000 flat quads, an empty delta each frame",
        open: |cx| open(cx, GridSize::K145, Phase::Static),
    },
    SceneEntry {
        name: "quads/145k/tick",
        about: "R1a's 145,000 flat quads, 100 single-quad rewrites a frame",
        open: |cx| open(cx, GridSize::K145, Phase::Tick),
    },
];

struct QuadScene {
    shared: Arc<DeviceShared>,
    window: WindowRenderer,
    target: RetainedTarget,
    grid: QuadGrid,
    delta: FrameDelta,
    phase: Phase,
}

fn open(cx: &OpenCx, size: GridSize, phase: Phase) -> Result<Box<dyn Scene>, OpenError> {
    let retained = cx.retained;
    if (retained.width, retained.height) != quads::TARGET || !retained.format.is_srgb() {
        return Err(OpenError::Other(format!(
            "the quad scenes draw only into kui-render's sRGB retained target at {} x {}",
            quads::TARGET.0,
            quads::TARGET.1
        )));
    }
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .map_err(|error| OpenError::NoAdapter(error.to_string()))?;
    let grid = QuadGrid::new(size);
    let config = WindowConfig {
        gpu_timing_frames: 0,
        ..grid.config()
    };
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, quads::TARGET.0, quads::TARGET.1);
    window.apply(&grid.full());
    window.render_full(&target);
    while !window.poll_completion() {
        std::thread::yield_now();
    }
    Ok(Box::new(QuadScene {
        shared,
        window,
        target,
        grid,
        delta: FrameDelta::new(),
        phase,
    }))
}

impl Scene for QuadScene {
    fn passes(&self) -> &'static [&'static str] {
        &["full redraw"]
    }

    fn device(&self) -> &wgpu::Device {
        self.shared.device()
    }

    fn queue(&self) -> &wgpu::Queue {
        self.shared.queue()
    }

    fn drawn_format(&self) -> Option<wgpu::TextureFormat> {
        Some(RetainedTarget::FORMAT)
    }

    fn submits_itself(&self) -> bool {
        true
    }

    fn frame(&mut self, cx: &mut FrameCx<'_>) {
        {
            // The app's side: what the scene asks of the renderer.
            let _app = Region::None.enter();
            self.grid.next(self.phase, &mut self.delta);
        }
        cx.mark("delta");
        self.window.begin_frame();
        cx.mark("poll");
        self.window.apply(&self.delta);
        cx.mark("apply");
        let timestamps = cx.timestamps(0);
        let (_, index) = self
            .window
            .render_full_timed(&self.target, timestamps, || cx.before_submit());
        cx.mark("encode+submit");
        if let Some(index) = index {
            cx.after_submit(index);
        }
    }
}
