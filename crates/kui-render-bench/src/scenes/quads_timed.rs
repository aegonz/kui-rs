//! The renderer's grid scenes in the `--scene` registry, drawn by the
//! renderer and timed by the harness.
//!
//! `quads/{1k,145k}/{static,tick}` (snapped flat quads),
//! `quads_class_flip/145k/roam` (a gradient roaming over the 145,000 flat
//! quads, one class flip each way a frame: the page as a long hover leaves
//! it, not only its first frames),
//! `rrect/145k/{static,tick}` (the old renderer's recorded scene, which the
//! 1.10x GPU bar compares against), `lines/50k/{static,tick}`,
//! `neumorphic/1k/{static,tick}` (synthetic full-fidelity cards),
//! `neumorphic_keys/1k/{static,tick}` (resting Soft Rubber keys, their
//! inner shadows one mirrored pair as the feel records them) and
//! `quad_mix/{small,large}/b{128,256,512,1024}` (rounded quads, every
//! (B+1)-th a gradient: the quad split's slim blocks of B records between
//! full ones, small on the 145,000-quad grid, large on 8,700 quads of
//! about 24 x 24 px). The hidden `--quad-slim-min K` flag sets the split's
//! threshold for the grid scenes (bench only): 0 draws every slim block
//! on its own, 4294967295 none.
//!
//! Each scene is one [`WindowRenderer`] on its own [`DeviceShared`],
//! drawing a [`SceneGrid`] into kui-render's retained target (3024 × 1964,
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

use super::SceneGrid;
use super::lines::LineGrid;
use super::neumorphic::NeumorphicGrid;
use super::neumorphic_keys::NeumorphicKeys;
use super::quads::{self, GridSize, Phase, QuadGrid, QuadStyle};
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
    SceneEntry {
        name: "quads_class_flip/145k/roam",
        about: "R1a's 145,000 flat quads, a gradient roaming one quad a frame (the one before flat again): class flips only",
        open: |cx| open(cx, GridSize::K145, Phase::ClassFlip),
    },
    SceneEntry {
        name: "rrect/145k/static",
        about: "145,000 rounded quads (1 pt corners), the old renderer's recorded scene, an empty delta each frame",
        open: |cx| open_grid(cx, rounded(), Phase::Static),
    },
    SceneEntry {
        name: "rrect/145k/tick",
        about: "145,000 rounded quads (1 pt corners), 100 single-quad rewrites a frame",
        open: |cx| open_grid(cx, rounded(), Phase::Tick),
    },
    SceneEntry {
        name: "lines/50k/static",
        about: "50,000 pixel-fixed, snapped chart-grid lines 2-6 px wide, an empty delta each frame",
        open: |cx| open_grid(cx, Box::new(LineGrid::new()), Phase::Static),
    },
    SceneEntry {
        name: "lines/50k/tick",
        about: "50,000 chart-grid lines, 100 single-line rewrites a frame",
        open: |cx| open_grid(cx, Box::new(LineGrid::new()), Phase::Tick),
    },
    SceneEntry {
        name: "neumorphic/1k/static",
        about: "1,000 full-fidelity neumorphic cards (5,000 quads: outer, gradient, inset, bevel), empty delta",
        open: |cx| open_grid(cx, Box::new(NeumorphicGrid::new()), Phase::Static),
    },
    SceneEntry {
        name: "neumorphic/1k/tick",
        about: "1,000 full-fidelity neumorphic cards (5,000 quads), 100 card rewrites a frame",
        open: |cx| open_grid(cx, Box::new(NeumorphicGrid::new()), Phase::Tick),
    },
    SceneEntry {
        name: "neumorphic_keys/1k/static",
        about: "1,000 resting Soft Rubber keys as the feel records them (4,000 quads: 2 outer, gradient face, a mirrored inner pair), empty delta",
        open: |cx| open_grid(cx, Box::new(NeumorphicKeys::new()), Phase::Static),
    },
    SceneEntry {
        name: "neumorphic_keys/1k/tick",
        about: "1,000 resting Soft Rubber keys as the feel records them (4,000 quads), 100 keys recorded again a frame",
        open: |cx| open_grid(cx, Box::new(NeumorphicKeys::new()), Phase::Tick),
    },
    SceneEntry {
        name: "quad_mix/small/b128",
        about: "145,000 rounded quads (about 4 x 5 px), every 129th a gradient (slim blocks of 128), empty delta; --quad-slim-min sets K",
        open: |cx| open_mix(cx, GridSize::K145, 128),
    },
    SceneEntry {
        name: "quad_mix/small/b256",
        about: "145,000 rounded quads (about 4 x 5 px), every 257th a gradient (slim blocks of 256), empty delta; --quad-slim-min sets K",
        open: |cx| open_mix(cx, GridSize::K145, 256),
    },
    SceneEntry {
        name: "quad_mix/small/b512",
        about: "145,000 rounded quads (about 4 x 5 px), every 513th a gradient (slim blocks of 512), empty delta; --quad-slim-min sets K",
        open: |cx| open_mix(cx, GridSize::K145, 512),
    },
    SceneEntry {
        name: "quad_mix/small/b1024",
        about: "145,000 rounded quads (about 4 x 5 px), every 1025th a gradient (slim blocks of 1024), empty delta; --quad-slim-min sets K",
        open: |cx| open_mix(cx, GridSize::K145, 1024),
    },
    SceneEntry {
        name: "quad_mix/large/b128",
        about: "8,700 rounded quads (about 24 x 24 px), every 129th a gradient (slim blocks of 128), empty delta; --quad-slim-min sets K",
        open: |cx| open_mix(cx, GridSize::K9, 128),
    },
    SceneEntry {
        name: "quad_mix/large/b256",
        about: "8,700 rounded quads (about 24 x 24 px), every 257th a gradient (slim blocks of 256), empty delta; --quad-slim-min sets K",
        open: |cx| open_mix(cx, GridSize::K9, 256),
    },
    SceneEntry {
        name: "quad_mix/large/b512",
        about: "8,700 rounded quads (about 24 x 24 px), every 513th a gradient (slim blocks of 512), empty delta; --quad-slim-min sets K",
        open: |cx| open_mix(cx, GridSize::K9, 512),
    },
    SceneEntry {
        name: "quad_mix/large/b1024",
        about: "8,700 rounded quads (about 24 x 24 px), every 1025th a gradient (slim blocks of 1024), empty delta; --quad-slim-min sets K",
        open: |cx| open_mix(cx, GridSize::K9, 1024),
    },
];

/// The rounded-quad scene's grid; the bar check states it as the scene's
/// label ([`crate::recorded::run_scene`]).
pub const ROUNDED_GRID: GridSize = GridSize::K145;

fn rounded() -> Box<dyn SceneGrid> {
    Box::new(QuadGrid::with_style(ROUNDED_GRID, QuadStyle::Rounded))
}

struct GridScene {
    shared: Arc<DeviceShared>,
    window: WindowRenderer,
    target: RetainedTarget,
    grid: Box<dyn SceneGrid>,
    delta: FrameDelta,
    phase: Phase,
}

fn open(cx: &OpenCx, size: GridSize, phase: Phase) -> Result<Box<dyn Scene>, OpenError> {
    open_grid(cx, Box::new(QuadGrid::new(size)), phase)
}

/// A `quad_mix` scene: the rounded grid of `size` with every (`block` +
/// 1)-th quad a gradient, an empty delta each frame.
fn open_mix(cx: &OpenCx, size: GridSize, block: usize) -> Result<Box<dyn Scene>, OpenError> {
    open_grid(
        cx,
        Box::new(QuadGrid::gradient_mix(size, block)),
        Phase::Static,
    )
}

fn open_grid(
    cx: &OpenCx,
    grid: Box<dyn SceneGrid>,
    phase: Phase,
) -> Result<Box<dyn Scene>, OpenError> {
    let retained = cx.retained;
    if (retained.width, retained.height) != quads::TARGET || !retained.format.has_srgb_suffix() {
        return Err(OpenError::Other(format!(
            "the grid scenes draw only into kui-render's sRGB retained target at {} x {}",
            quads::TARGET.0,
            quads::TARGET.1
        )));
    }
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .map_err(|error| OpenError::NoAdapter(error.to_string()))?;
    let config = WindowConfig {
        gpu_timing_frames: 0,
        ..grid.config()
    };
    let mut window = WindowRenderer::new(&shared, config);
    if let Some(slim_min) = cx.quad_slim_min {
        window.set_quad_split(slim_min, true);
    }
    let target = RetainedTarget::new(&shared, quads::TARGET.0, quads::TARGET.1);
    grid.prepare(&shared);
    window.apply(&grid.full());
    window.render_full(&target);
    while !window.poll_completion() {
        std::thread::yield_now();
    }
    Ok(Box::new(GridScene {
        shared,
        window,
        target,
        grid,
        delta: FrameDelta::new(),
        phase,
    }))
}

impl Scene for GridScene {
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

#[cfg(test)]
mod tests {
    use kui_records::FrameDelta;
    use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, SLIM_MIN, WindowConfig};

    use super::{LineGrid, NeumorphicGrid, NeumorphicKeys, Phase, QuadGrid, SceneGrid, quads};

    /// Each grid scene's draws per frame, and of them the full quad
    /// pipeline's, on its FULL frame and its first tick: with the slim
    /// pipeline and with every quad full. The split adds no draw to any of
    /// them: the plain grids draw slim alone, and the neumorphic pages'
    /// slim runs (the outer shadows) sit in blocks too short to draw on
    /// their own. `--nocapture` prints the counts.
    type MakeGrid = fn() -> Box<dyn SceneGrid>;

    #[test]
    fn the_quad_split_adds_no_draw_to_the_grid_scenes() {
        let shared = DeviceShared::new(&DeviceOptions::default()).expect("a GPU adapter");
        let grids: [(&str, MakeGrid); 5] = [
            ("quads/145k", || {
                Box::new(QuadGrid::new(quads::GridSize::K145))
            }),
            ("rrect/145k", super::rounded),
            ("lines/50k", || Box::new(LineGrid::new())),
            ("neumorphic/1k", || Box::new(NeumorphicGrid::new())),
            ("neumorphic_keys/1k", || Box::new(NeumorphicKeys::new())),
        ];
        for (name, grid) in grids {
            let counts = [true, false].map(|slim| {
                let mut grid = grid();
                let config = WindowConfig {
                    gpu_timing_frames: 0,
                    ..grid.config()
                };
                let mut window = kui_render::WindowRenderer::new(&shared, config);
                window.set_quad_split(SLIM_MIN, slim);
                let target = RetainedTarget::new(&shared, quads::TARGET.0, quads::TARGET.1);
                grid.prepare(&shared);
                window.apply(&grid.full());
                let first = window.render_full(&target);
                let mut delta = FrameDelta::new();
                grid.next(Phase::Tick, &mut delta);
                window.apply(&delta);
                let tick = window.render_full(&target);
                [first, tick].map(|report| (report.draws, report.full_draws))
            });
            eprintln!(
                "{name}: draws (full) FULL frame {:?}, tick {:?}; all full {:?}, {:?}",
                counts[0][0], counts[0][1], counts[1][0], counts[1][1]
            );
            for ((draws, full), (old, _)) in counts[0].into_iter().zip(counts[1]) {
                assert_eq!(draws, old, "{name}: the split adds no draw");
                if matches!(name, "quads/145k" | "rrect/145k" | "lines/50k") {
                    assert_eq!(full, 0, "{name}: a plain grid draws slim");
                } else {
                    assert!(full > 0, "{name}: gradients and insets draw full");
                }
            }
        }
    }
}
