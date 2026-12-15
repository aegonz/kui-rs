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
//! timing check's `render/composite_only` and its allocation rows;
//! [`CompositeOnly::dimmed`] the same under a modal's dim
//! (`render/composite_dim`).
//! [`BandTick`] and [`BurstTick`] are the overlay band's timing-check rows
//! (`render/band_tick`, `fx/burst_64`). `fx/burst_64` is also a `--scene`:
//! the same tick with its composite pass timed, so the emitter draws' GPU
//! time has a row (the timing check reads the CPU's).

use std::sync::Arc;
use std::time::Duration;

use kui_records::{
    BurstSpec, DeltaCapacity, DeltaFlags, EmitterBlend, EmitterCurve, EmitterRec, EmitterShape,
    FrameDelta, Layer, LineCap, LineRec, Paint, PaletteEntry, PresentTime, PropId, QuadRec,
    RowIndex, RowKind, RowLocal, SegmentHeader, SegmentId,
};
use kui_render::{
    DeviceOptions, DeviceShared, Outcome, RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_types::Color;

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
        name: "composite/list_2k/band",
        about: "the 2,000-row list's retained target composited with four Layer::Overlay band quads in the same render pass",
        open: |cx| open(cx, Arm::Band),
    },
    SceneEntry {
        name: "composite/list_2k/dim",
        about: "composite/list_2k/pass under a modal's dim of 0.4: the composite's dim pipeline and blend constant (design 1.3 bar 2's GPU read)",
        open: |cx| open(cx, Arm::Dim),
    },
    SceneEntry {
        name: "composite/list_2k/band_dim",
        about: "composite/list_2k/band under a dim of 0.4 whose modal starts at the third band quad: the first two drawn with the dimmed pipelines",
        open: |cx| open(cx, Arm::BandDim),
    },
    SceneEntry {
        name: "composite/list_2k/copy",
        about: "the same target copied onto a COPY_DST drawable each frame, as before the composite (no pass rows)",
        open: |cx| open(cx, Arm::Copy),
    },
    SceneEntry {
        name: "fx/burst_64",
        about: "64 live overlay-band bursts of 64 particles each, one 120 Hz refresh of planned time a frame: the band's time uniform and the composite of the target and the emitter draws, its pass timed",
        open: open_burst,
    },
];

/// `fx/burst_64` as a `--scene`: [`BurstTick`] with its composite timed.
fn open_burst(cx: &OpenCx) -> Result<Box<dyn Scene>, OpenError> {
    let (retained, drawable) = (cx.retained, cx.drawable);
    if (retained.width, retained.height) != quads::TARGET
        || (drawable.width, drawable.height) != quads::TARGET
        || retained.format != RetainedTarget::FORMAT
        || drawable.format != RetainedTarget::FORMAT
    {
        return Err(OpenError::Other(format!(
            "fx/burst_64 draws kui-render's retained target at {} x {} onto a drawable of the \
             same size, both {:?}",
            quads::TARGET.0,
            quads::TARGET.1,
            RetainedTarget::FORMAT
        )));
    }
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .map_err(|error| OpenError::NoAdapter(error.to_string()))?;
    Ok(Box::new(BurstScene(BurstTick::new(&shared))))
}

struct BurstScene(BurstTick);

impl Scene for BurstScene {
    fn passes(&self) -> &'static [&'static str] {
        &["composite"]
    }

    fn device(&self) -> &wgpu::Device {
        self.0.shared.device()
    }

    fn queue(&self) -> &wgpu::Queue {
        self.0.shared.queue()
    }

    fn drawn_format(&self) -> Option<wgpu::TextureFormat> {
        Some(RetainedTarget::FORMAT)
    }

    fn submits_itself(&self) -> bool {
        true
    }

    fn frame(&mut self, cx: &mut FrameCx<'_>) {
        self.0.tick(Some(cx));
    }
}

/// The composite scenes' modal dim ([`Arm::Dim`], [`Arm::BandDim`]), and
/// `render/composite_dim`'s.
pub const SCENE_DIM: f32 = 0.4;

/// Segment base index and movable row for the overlay-band bench fixtures
/// (well above `ListScene::Rows2k`'s segments and rows).
const BAND_SEG_BASE: u32 = 3000;
const BAND_SEG_COUNT: u32 = 4;

/// The band init delta's segment `i` (of [`BAND_SEG_COUNT`]): one id for
/// the writes and the dim that names one.
fn band_seg(i: u32) -> SegmentId {
    SegmentId::new(BAND_SEG_BASE + i, 1).expect("valid seg")
}
const BAND_ROW: u32 = 8;

/// How a frame puts the target on the drawable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    /// The composite pass.
    Pass,
    /// The composite pass with active overlay-band quads drawn on top.
    Band,
    /// [`Arm::Pass`] under a modal's dim.
    Dim,
    /// [`Arm::Band`] under a modal's dim, the modal at the third quad.
    BandDim,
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
    let mut cfg = list.config();
    let band = matches!(arm, Arm::Band | Arm::BandDim);
    if band {
        cfg.max_rows = cfg.max_rows.max(16);
        cfg.max_segments = cfg.max_segments.max(4096);
    }
    let mut window = WindowRenderer::new(&shared, cfg);
    let target = RetainedTarget::new(&shared, quads::TARGET.0, quads::TARGET.1);
    let mut full = list.full();
    if arm == Arm::Dim {
        full.set_base_dim(SCENE_DIM, None);
    }
    window.apply(&full);
    if band {
        assert_eq!(window.render(&target).outcome, Outcome::Full);
        let mut band_init = build_band_init_delta();
        if arm == Arm::BandDim {
            band_init.set_base_dim(SCENE_DIM, Some(band_seg(2)));
        }
        window.apply(&band_init);
        assert_eq!(window.render(&target).outcome, Outcome::IdenticalComposite);
    } else {
        window.render_full(&target);
    }
    while !window.poll_completion() {
        std::thread::yield_now();
    }
    let usage = match arm {
        Arm::Pass | Arm::Band | Arm::Dim | Arm::BandDim => wgpu::TextureUsages::RENDER_ATTACHMENT,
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
            Arm::Pass | Arm::Band | Arm::Dim | Arm::BandDim => &["composite"],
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
            Arm::Pass | Arm::Band | Arm::Dim | Arm::BandDim => self.window.composite_timed(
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

/// Mount four `Layer::Overlay` quads on their own movable affine row above the
/// retained list scene.
fn build_band_init_delta() -> FrameDelta {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 4096,
        segments: 8,
        runs: 8,
        edits: 8,
        ids: 8,
    });
    let band_prop = PropId::new(BAND_ROW, 0).expect("valid row");
    delta.write_row(
        band_prop,
        RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine),
    );
    let band_row_idx = RowIndex::new(BAND_ROW).expect("valid row index");
    for i in 0..BAND_SEG_COUNT {
        let x = 32.0 + (i as f32) * 140.0;
        let rect = [x, 32.0, x + 96.0, 72.0];
        let mut seg = delta.begin_segment(SegmentHeader {
            id: band_seg(i),
            layer: Layer::Overlay,
            order_key: u64::from(i + 1),
            root_row: band_row_idx,
            clip_group: 0,
        });
        let quad = QuadRec::new(
            rect,
            Paint::Literal(Color::rgba(40, 140, 240, 210)),
            band_row_idx,
        );
        seg.push(&[quad]);
        seg.finish();
    }
    delta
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
        texture_binding_view_dimension: None,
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
        Self::with_dim(shared, None)
    }

    /// [`Self::new`] under a modal's dim of `dim` (and no band item): the
    /// composite's second pipeline and its blend constant
    /// (`render/composite_dim`).
    pub fn dimmed(shared: &Arc<DeviceShared>, dim: f32) -> Self {
        Self::with_dim(shared, Some(dim))
    }

    fn with_dim(shared: &Arc<DeviceShared>, dim: Option<f32>) -> Self {
        let list = ListScene::new(ListSize::Rows2k);
        let mut window = WindowRenderer::new(shared, list.config());
        let target = RetainedTarget::new(shared, quads::TARGET.0, quads::TARGET.1);
        let mut full = list.full();
        if let Some(dim) = dim {
            full.set_base_dim(dim, None);
        }
        window.apply(&full);
        window.render_full(&target);
        assert_eq!(
            window.has_band_work(),
            dim.is_some(),
            "a new dim, and only a dim, owes a composite here"
        );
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
        self.last = Some(
            self.shared
                .submit(commands)
                .expect("a bench frame is submitted (wgpu submits nothing on a lost device)"),
        );
    }

    /// Blocks until the last frame is done ([`DeviceShared::wait`], up to
    /// 10 s), so the next frame starts on an idle queue, as the timing
    /// check's scene workloads start theirs. It sleeps between its polls:
    /// a spinning wait would add instructions of its own to the row's
    /// off-thread share, and they are not product work (F-333). The polls,
    /// and what wgpu frees in them, count in the wgpu region, as a window's
    /// completion check counts its own (kui-render's `gpu::poll`).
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
        if let Some(index) = self.last.take() {
            self.shared
                .wait(&index, Duration::from_secs(10))
                .unwrap_or_else(|error| panic!("a composite frame did not complete: {error}"));
            assert!(
                !self.shared.is_lost(),
                "a composite frame completed on a lost device"
            );
        }
    }
}

/// Overlay-band tick (`render/band_tick`, R4-4a R6).
///
/// Draws the 2,000-row list once into the retained target, then each frame
/// rewrites one overlay-band quad and moves the overlay row
/// (`Outcome::IdenticalComposite`, zero base redraw), composites target + band
/// onto the drawable, submits, and notes the band submission.
///
/// Made by [`BandTick::with_figure`] with [`BandFigure::Spokes`], it is
/// `render/spinner_tick`: the same frames with a spinner's eight lines in the
/// quad's place.
pub struct BandTick {
    shared: Arc<DeviceShared>,
    figure: BandFigure,
    /// The spokes' places, set once: a spinner's Paint computes them, and
    /// `widgets/spinner_tick` counts that, so this row does not.
    spokes: [LineRec; 8],
    window: WindowRenderer,
    target: RetainedTarget,
    drawable: wgpu::Texture,
    delta: FrameDelta,
    tick: u32,
    last: Option<wgpu::SubmissionIndex>,
}

/// What a [`BandTick`] writes each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandFigure {
    /// One quad.
    Quad,
    /// Eight round-ended lines, each of another strength each frame, as a
    /// `kui_widgets::Spinner` of 16 points at 2x records them.
    Spokes,
}

/// A spinner's eight lines, drawn with `row`, before their inks.
fn spokes(row: RowIndex) -> [LineRec; 8] {
    std::array::from_fn(|i| {
        let (sin, cos) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
        let at = |radius: f32| [48.0 + sin * radius, 48.0 - cos * radius];
        let ink = Paint::Literal(Color::rgba(200, 200, 208, 255));
        LineRec::new(at(9.0), at(14.0), 4.0, ink, row).with_cap(LineCap::Round)
    })
}

/// `spokes` at refresh `tick`: each of another strength.
fn turned(spokes: &[LineRec; 8], tick: u32) -> [LineRec; 8] {
    std::array::from_fn(|i| {
        let alpha = (tick * 2).wrapping_sub(i as u32 * 32) as u8;
        spokes[i].with_color(Paint::Literal(Color::rgba(200, 200, 208, alpha | 0x20)))
    })
}

impl BandTick {
    /// Build the 2,000-row retained target plus four overlay-band segments on
    /// `shared` and complete the initial full frame; each frame rewrites one
    /// quad.
    ///
    /// The timing check builds a branch with its base's `ab` driver, which
    /// calls this: it keeps its one argument.
    pub fn new(shared: &Arc<DeviceShared>) -> Self {
        Self::with_figure(shared, BandFigure::Quad)
    }

    /// [`BandTick::new`], each frame writing `figure`.
    pub fn with_figure(shared: &Arc<DeviceShared>, figure: BandFigure) -> Self {
        let list = ListScene::new(ListSize::Rows2k);
        let mut cfg = list.config();
        cfg.max_rows = cfg.max_rows.max(16);
        cfg.max_segments = cfg.max_segments.max(4096);
        let mut window = WindowRenderer::new(shared, cfg);
        let target = RetainedTarget::new(shared, quads::TARGET.0, quads::TARGET.1);
        window.apply(&list.full());
        assert_eq!(window.render(&target).outcome, Outcome::Full);
        let band_init = build_band_init_delta();
        window.apply(&band_init);
        let init_rep = window.render(&target);
        assert_eq!(init_rep.outcome, Outcome::IdenticalComposite);
        while !window.poll_completion() {
            std::thread::yield_now();
        }
        let drawable = drawable_texture(
            shared,
            quads::TARGET,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 2048,
            segments: 4,
            runs: 4,
            edits: 4,
            ids: 4,
        });
        Self {
            shared: Arc::clone(shared),
            figure,
            spokes: spokes(RowIndex::new(BAND_ROW).expect("valid row index")),
            window,
            target,
            drawable,
            delta,
            tick: 0,
            last: None,
        }
    }

    /// One steady band-only frame: rewrite one overlay quad (or the spokes),
    /// translate the overlay row, apply + render (`IdenticalComposite`),
    /// composite, submit, and note the band submission.
    pub fn frame(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        let dx = ((self.tick % 64) as f32) * 2.0;
        let blue = 160u8.wrapping_add((self.tick & 0x3f) as u8);
        self.delta.reset();
        let band_prop = PropId::new(BAND_ROW, 0).expect("valid row");
        self.delta.write_row(
            band_prop,
            RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine).with_affine([
                [1.0, 0.0],
                [0.0, 1.0],
                [dx, 0.0],
            ]),
        );
        let band_row_idx = RowIndex::new(BAND_ROW).expect("valid row index");
        let rect = [32.0, 32.0, 128.0, 72.0];
        let mut seg = self.delta.begin_segment(SegmentHeader {
            id: SegmentId::new(BAND_SEG_BASE, 1).expect("valid seg"),
            layer: Layer::Overlay,
            order_key: 1,
            root_row: band_row_idx,
            clip_group: 0,
        });
        let quad = QuadRec::new(
            rect,
            Paint::Literal(Color::rgba(40, 140, blue, 210)),
            band_row_idx,
        );
        match self.figure {
            BandFigure::Quad => seg.push(&[quad]),
            BandFigure::Spokes => seg.push(&turned(&self.spokes, self.tick)),
        }
        seg.finish();

        self.window.apply(&self.delta);
        let report = self.window.render(&self.target);
        assert_eq!(
            report.outcome,
            Outcome::IdenticalComposite,
            "render/band_tick must skip retained target redraw"
        );
        assert!(
            self.window.has_band_work(),
            "render/band_tick must report owed overlay-band composite"
        );
        let mut encoder = {
            let _wgpu = Region::Wgpu.enter();
            self.shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("band tick"),
                })
        };
        self.window
            .composite(&mut encoder, &self.target, &self.drawable);
        let index = {
            let _wgpu = Region::Wgpu.enter();
            let commands = encoder.finish();
            self.shared
                .submit(commands)
                .expect("a bench frame is submitted (wgpu submits nothing on a lost device)")
        };
        assert!(self.window.note_band_submission(index.clone()));
        self.last = Some(index);
    }

    /// Blocks until the last frame's composite submission completes.
    pub fn wait(&mut self) {
        let _wgpu = Region::Wgpu.enter();
        if let Some(index) = self.last.take() {
            self.shared
                .wait(&index, Duration::from_secs(10))
                .unwrap_or_else(|error| panic!("a band_tick frame did not complete: {error}"));
            assert!(
                !self.shared.is_lost(),
                "a band_tick frame completed on a lost device"
            );
        }
    }

    /// Snapshot the window's renderer counters (upload waits, free-queue waits,
    /// staged vs in-place copies).
    pub fn counters(&self) -> kui_render::Counters {
        self.window.counters()
    }
}

/// Live emitters in [`BurstTick`]'s overlay segment.
const BURSTS: u32 = 64;
/// [`BurstTick`]'s planned-time step: one refresh of a 120 Hz display.
const TICK_NS: u64 = 8_333_333;
/// [`BurstTick`]'s first planned time (an uptime past a minute, so the
/// 64-bit time split is exercised).
const BURST_T0_NS: u64 = 90_000_000_000;

/// Overlay-band emitter tick (`fx/burst_64`, R4-4ab M9).
///
/// A backdrop quad drawn once into the retained target and one overlay
/// segment of 64 one-shot bursts (`BURSTS`) of 64 particles each (4,096
/// instances), alive for the whole run. Each frame advances the planned
/// present time one 120 Hz refresh: an apply of a delta that carries only
/// that time (the emitter schedule's steady `O(1)` tick), a render
/// (`Outcome::IdenticalComposite`: the band's 16-byte time uniform, no
/// retained redraw), the composite of the target and the 64 emitter draws,
/// the submit and the band submission's note.
pub struct BurstTick {
    shared: Arc<DeviceShared>,
    window: WindowRenderer,
    target: RetainedTarget,
    drawable: wgpu::Texture,
    delta: FrameDelta,
    tick: u64,
    last: Option<wgpu::SubmissionIndex>,
}

impl BurstTick {
    /// Build the backdrop and the 64 emitters (`BURSTS`) on `shared` and
    /// complete the initial full frame.
    ///
    /// # Panics
    ///
    /// When the first frame does not draw whole or draws no band.
    pub fn new(shared: &Arc<DeviceShared>) -> Self {
        let config = WindowConfig {
            max_quads: 4096,
            max_lines: 4096,
            max_glyphs: 4096,
            max_rows: 16,
            max_segments: 4096,
            max_runs: 4096,
            max_pending_frees: 4096,
            ..WindowConfig::default()
        };
        let mut window = WindowRenderer::new(shared, config);
        let target = RetainedTarget::new(shared, quads::TARGET.0, quads::TARGET.1);
        window.apply(&burst_init_delta());
        assert_eq!(window.render(&target).outcome, Outcome::Full);
        assert!(window.has_band(), "fx/burst_64 draws its bursts");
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
            delta: FrameDelta::with_capacity(DeltaCapacity {
                arena_bytes: 256,
                segments: 1,
                runs: 1,
                edits: 1,
                ids: 1,
            }),
            tick: 0,
            last: None,
        }
    }

    /// One steady emitter tick: the planned time one refresh on, apply and
    /// render (`IdenticalComposite`), composite, submit, note.
    ///
    /// # Panics
    ///
    /// When the frame redraws the retained target or owes no band
    /// composite: it measured something else.
    pub fn frame(&mut self) {
        self.tick(None);
    }

    /// [`Self::frame`], its composite timed and its submit bracketed by
    /// `cx` when the harness runs it (`fx/burst_64` as a `--scene`).
    fn tick(&mut self, mut cx: Option<&mut FrameCx<'_>>) {
        self.tick += 1;
        self.delta.reset();
        self.delta.target = PresentTime {
            host_ns: BURST_T0_NS + self.tick * TICK_NS,
        };
        self.window.apply(&self.delta);
        let report = self.window.render(&self.target);
        assert_eq!(
            report.outcome,
            Outcome::IdenticalComposite,
            "fx/burst_64 must skip the retained target"
        );
        assert!(
            self.window.has_band_work(),
            "fx/burst_64 owes the emitters' composite every tick"
        );
        let mut encoder = {
            let _wgpu = Region::Wgpu.enter();
            self.shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("burst tick"),
                })
        };
        let timestamps = cx.as_deref().and_then(|cx| cx.timestamps(0));
        self.window
            .composite_timed(&mut encoder, &self.target, &self.drawable, timestamps);
        let commands = {
            let _wgpu = Region::Wgpu.enter();
            encoder.finish()
        };
        if let Some(cx) = cx.as_deref_mut() {
            cx.mark("encode");
            cx.before_submit();
        }
        let index = {
            let _wgpu = Region::Wgpu.enter();
            self.shared
                .submit(commands)
                .expect("a bench frame is submitted (wgpu submits nothing on a lost device)")
        };
        if let Some(cx) = cx {
            cx.after_submit(index.clone());
        }
        assert!(self.window.note_band_submission(index.clone()));
        self.last = Some(index);
    }

    /// Blocks until the last frame's composite submission completes.
    ///
    /// # Panics
    ///
    /// When it does not complete in 10 s, or the device was lost.
    pub fn wait(&mut self) {
        let _wgpu = Region::Wgpu.enter();
        if let Some(index) = self.last.take() {
            self.shared
                .wait(&index, Duration::from_secs(10))
                .unwrap_or_else(|error| panic!("a burst tick did not complete: {error}"));
            assert!(
                !self.shared.is_lost(),
                "a burst tick completed on a lost device"
            );
        }
    }
}

/// [`BurstTick`]'s first frame: the root row, two palette entries, a
/// backdrop over the target and the [`BURSTS`] bursts in one overlay
/// segment, an 8 x 8 grid of them, alternating blend and shape. Each lives
/// 30 s, past every tick the run draws.
fn burst_init_delta() -> FrameDelta {
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    delta.target = PresentTime {
        host_ns: BURST_T0_NS,
    };
    delta.write_row(
        PropId::new(0, 0).expect("root prop"),
        RowLocal::new(None, RowKind::Affine),
    );
    delta
        .write_palette(
            1,
            &[
                PaletteEntry::from_color(Color::rgb(255, 150, 60)),
                PaletteEntry::from_color(Color::rgb(90, 200, 255)),
            ],
        )
        .expect("palette write");
    let (w, h) = (quads::TARGET.0 as f32, quads::TARGET.1 as f32);
    let mut backdrop = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(0, 1).expect("valid seg"),
        layer: Layer::Base,
        order_key: 0,
        root_row: RowIndex::ZERO,
        clip_group: 0,
    });
    backdrop.push(&[QuadRec::new(
        [0.0, 0.0, w, h],
        Paint::Literal(Color::rgb(16, 20, 28)),
        RowIndex::ZERO,
    )]);
    backdrop.finish();
    let bursts: Vec<EmitterRec> = (0..BURSTS)
        .map(|i| {
            let (col, row) = (i % 8, i / 8);
            EmitterRec::burst(BurstSpec {
                anchor: [w * (col as f32 + 0.5) / 8.0, h * (row as f32 + 0.5) / 8.0],
                count: 64,
                speed: [60.0, 180.0],
                cone: [0.0, std::f32::consts::TAU],
                gravity: 120.0,
                drag: 1.2,
                size: [6.0, 2.0],
                fade: EmitterCurve::EaseOut,
                seed: 0x5EED_0000 + i,
                palette_slot: 1 + (i % 2) as u16,
                blend: if i % 2 == 0 {
                    EmitterBlend::Over
                } else {
                    EmitterBlend::Add
                },
                shape: if i % 3 == 0 {
                    EmitterShape::Spark
                } else {
                    EmitterShape::Disc
                },
                start_ns: BURST_T0_NS,
                life_ms: 30_000,
                row: RowIndex::ZERO,
            })
        })
        .collect();
    let mut seg = delta.begin_segment(SegmentHeader {
        id: SegmentId::new(1, 1).expect("valid seg"),
        layer: Layer::Overlay,
        order_key: 1,
        root_row: RowIndex::ZERO,
        clip_group: 0,
    });
    seg.push(&bursts);
    seg.finish();
    delta
}
