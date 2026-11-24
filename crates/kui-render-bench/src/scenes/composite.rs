//! The composite in the `--scene` registry: kui-render's retained target
//! put on a drawable-sized texture every frame, timed by the harness,
//! paced or back to back, headless.
//!
//! `composite/list_2k/pass` and `composite/list_2k/copy`: the 2,000-row
//! list drawn once into the retained target (3024 × 1964,
//! `Bgra8UnormSrgb`). Each frame draws nothing new and puts the target on
//! the drawable, an owed repaint's whole frame and every frame's last
//! step:
//!
//! - `pass` through [`WindowRenderer::composite_timed`] (the clear and
//!   the triangle), its pass timed, onto a drawable with no
//!   usage but `RENDER_ATTACHMENT`, as a `framebufferOnly` drawable is;
//! - `copy` through the `copy_texture_to_texture` it replaced, onto a
//!   drawable with `COPY_DST` as well. A copy writes no pass timestamps:
//!   this arm has no pass rows, only the CPU rows and the command
//!   buffer's GPU bracket.
//!
//! A frame's encode row ends after `CommandEncoder::finish`, where
//! wgpu-core validates the pass and encodes the Metal commands.
//!
//! The scene submits through the harness ([`FrameCx::submit`]).
//!
//! [`CompositeOnly`] is the same pass arm outside the harness, for the
//! timing check's `render/composite_only` and its allocation rows.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, WindowRenderer};

use super::list::{ListScene, ListSize};
use super::quads;
use crate::counters::Region;
use crate::gpu::OpenError;
use crate::harness::{FrameCx, OpenCx, Scene, SceneEntry};

pub static SCENES: &[SceneEntry] = &[
    SceneEntry {
        name: "composite/list_2k/pass",
        about: "the 2,000-row list's retained target composited onto a framebuffer-only drawable each frame, nothing redrawn",
        open: |cx| open(cx, Arm::Pass),
    },
    SceneEntry {
        name: "composite/list_2k/copy",
        about: "the same target copied onto a COPY_DST drawable each frame, as before the composite (no pass rows)",
        open: |cx| open(cx, Arm::Copy),
    },
];

/// How a frame puts the target on the drawable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    /// The composite pass.
    Pass,
    /// The copy it replaced.
    Copy,
}

struct CompositeScene {
    shared: Arc<DeviceShared>,
    window: WindowRenderer,
    target: RetainedTarget,
    drawable: wgpu::Texture,
    arm: Arm,
}

fn open(cx: &OpenCx, arm: Arm) -> Result<Box<dyn Scene>, OpenError> {
    let (retained, drawable) = (cx.retained, cx.drawable);
    if (retained.width, retained.height) != quads::TARGET
        || retained.format != RetainedTarget::FORMAT
        || drawable.format != RetainedTarget::FORMAT
    {
        return Err(OpenError::Other(format!(
            "the composite scenes draw kui-render's retained target at {} x {} onto a drawable, \
             both {:?}",
            quads::TARGET.0,
            quads::TARGET.1,
            RetainedTarget::FORMAT
        )));
    }
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .map_err(|error| OpenError::NoAdapter(error.to_string()))?;
    let list = ListScene::new(ListSize::Rows2k);
    let mut window = WindowRenderer::new(&shared, list.config());
    let target = RetainedTarget::new(&shared, quads::TARGET.0, quads::TARGET.1);
    window.apply(&list.full());
    window.render_full(&target);
    while !window.poll_completion() {
        std::thread::yield_now();
    }
    let usage = match arm {
        Arm::Pass => wgpu::TextureUsages::RENDER_ATTACHMENT,
        Arm::Copy => wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
    };
    let drawable = drawable_texture(&shared, (drawable.width, drawable.height), usage);
    Ok(Box::new(CompositeScene {
        shared,
        window,
        target,
        drawable,
        arm,
    }))
}

impl Scene for CompositeScene {
    fn passes(&self) -> &'static [&'static str] {
        match self.arm {
            Arm::Pass => &["composite"],
            Arm::Copy => &[],
        }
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

    fn frame(&mut self, cx: &mut FrameCx<'_>) {
        let mut encoder = {
            let _wgpu = Region::Wgpu.enter();
            self.shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("composite scene"),
                })
        };
        match self.arm {
            Arm::Pass => self.window.composite_timed(
                &mut encoder,
                &self.target,
                &self.drawable,
                cx.timestamps(0),
            ),
            Arm::Copy => {
                let _wgpu = Region::Wgpu.enter();
                let (width, height) = self.target.size();
                encoder.copy_texture_to_texture(
                    self.target.texture().as_image_copy(),
                    self.drawable.as_image_copy(),
                    wgpu::Extent3d {
                        width: width.min(self.drawable.width()),
                        height: height.min(self.drawable.height()),
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        let commands = {
            let _wgpu = Region::Wgpu.enter();
            encoder.finish()
        };
        cx.mark("encode");
        cx.submit([commands]);
    }
}

/// A drawable-sized texture in [`RetainedTarget::FORMAT`] with `usage`.
fn drawable_texture(
    shared: &DeviceShared,
    (width, height): (u32, u32),
    usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("composite scene drawable"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: RetainedTarget::FORMAT,
        usage,
        view_formats: &[],
    })
}

/// The composite alone (F-320), the composite's floor on its own row.
///
/// The 2,000-row list is drawn once into the retained target; then each
/// frame is a command encoder, the composite
/// ([`WindowRenderer::composite`]: the clear and one triangle) onto a
/// framebuffer-only drawable of the target's size, `finish` and the
/// submit. Nothing is drawn into the target, so a frame is the renderer's
/// and wgpu's part of an owed repaint (no acquire, no present, a plain
/// texture for the drawable) and of every frame's last step, most of it
/// wgpu's.
/// The encoder, `finish` and the submit count in the wgpu region, the
/// composite's own work in kui's.
pub struct CompositeOnly {
    shared: Arc<DeviceShared>,
    window: WindowRenderer,
    target: RetainedTarget,
    drawable: wgpu::Texture,
    last: Option<wgpu::SubmissionIndex>,
}

impl CompositeOnly {
    /// The list drawn into the target on `shared`, its frame completed.
    pub fn new(shared: &Arc<DeviceShared>) -> Self {
        let list = ListScene::new(ListSize::Rows2k);
        let mut window = WindowRenderer::new(shared, list.config());
        let target = RetainedTarget::new(shared, quads::TARGET.0, quads::TARGET.1);
        window.apply(&list.full());
        window.render_full(&target);
        while !window.poll_completion() {
            std::thread::yield_now();
        }
        let drawable = drawable_texture(
            shared,
            quads::TARGET,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        Self {
            shared: Arc::clone(shared),
            window,
            target,
            drawable,
            last: None,
        }
    }

    /// One frame: the encoder, the composite, `finish` and the submit.
    pub fn frame(&mut self) {
        let mut encoder = {
            let _wgpu = Region::Wgpu.enter();
            self.shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("composite only"),
                })
        };
        self.window
            .composite(&mut encoder, &self.target, &self.drawable);
        let _wgpu = Region::Wgpu.enter();
        let commands = encoder.finish();
        self.last = Some(self.shared.submit(commands));
    }

    /// Blocks until the last frame is done, so the next frame starts on an
    /// idle queue, as the timing check's scene workloads start theirs. It
    /// spins as theirs does (`SceneRun::wait`): zero-timeout polls with a
    /// yield between them, up to 10 s, so each frame starts on a thread
    /// that did not sleep. [`DeviceShared::wait`] sleeps 50 µs between its
    /// polls (F-333). The polls, and what wgpu frees in them, count in the
    /// wgpu region, as a window's completion check counts its own
    /// (kui-render's `gpu::poll`).
    ///
    /// # Panics
    ///
    /// When the frame is not done in 10 s, or the device is lost, so a run
    /// on a lost device never reads as an improvement:
    /// - lost before the submit: wgpu hands back an index past the last
    ///   one done, and the poll fails on it (a wrong submission index);
    /// - lost after it: the poll retires the frame and reports success,
    ///   and the device-lost flag, set by then, panics.
    pub fn wait(&mut self) {
        let _wgpu = Region::Wgpu.enter();
        let Some(index) = self.last.take() else {
            return;
        };
        let start = Instant::now();
        loop {
            let poll = wgpu::PollType::Wait {
                submission_index: Some(index.clone()),
                timeout: Some(Duration::ZERO),
            };
            match self.shared.poll(poll) {
                Ok(_) => break,
                Err(wgpu::PollError::Timeout) if start.elapsed() < WAIT_BOUND => {
                    std::thread::yield_now();
                }
                Err(error) => panic!("a composite frame did not complete: {error}"),
            }
        }
        assert!(
            !self.shared.is_lost(),
            "a composite frame completed on a lost device"
        );
    }
}

/// How long [`CompositeOnly::wait`] waits for a frame.
const WAIT_BOUND: Duration = Duration::from_secs(10);
