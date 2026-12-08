//! Overlay-band effect scenes (`WFX1b` / `WFX2`, look/motion design §3.4,
//! §5, §7.2), each driven through the calls the host makes (review B2).
//!
//! Each scene is a window's phases: a grid of Soft Rubber keys, at rest, in
//! the 3024 × 1964 target at scale 2. Per frame the planned present time
//! moves one 120 Hz refresh on: `delta.target` is set from it and
//! [`Phases::frame_sampled`] runs at it, which stamps every newly played
//! band record and publishes the band. The delta is applied and rendered
//! (`Outcome::IdenticalComposite`: the band's time uniform, no retained
//! redraw), then the target and the band are composited, submitted, and the
//! band's submission noted. The records come from `kui_widgets::fx`'s
//! builders, played on the keys' nodes as a cue's are: no record is built
//! with a start time, the band table stamps each one.
//!
//! - `fx/burst_1`: one key's 64-particle burst, played again every
//!   [`REPLAY_FRAMES`] frames, inside its 1.2 s life, so it is always live.
//! - `fx/budget_full`: the window's whole band budget, 64 keys each with a
//!   64-particle burst ([`MAX_WINDOW_EMITTERS`] emitters, all
//!   [`MAX_WINDOW_PARTICLES`] sprites, up to 16 pt), each played again every
//!   [`REPLAY_FRAMES`] frames. The starts are staggered over that cycle
//!   (review S7), so the sprites' overdraw holds steady instead of peaking
//!   together; about one frame in two plays a burst again and republishes
//!   the band.
//! - `fx/ambient_drift_4`: four keys under a feel whose Neutral key drifts;
//!   the keys' own `Props` start the drifts. It measures a drift's cost per
//!   frame at a fixed 120 Hz. The product paces a loop by its perceptual
//!   step and asks for fewer frames; no row here measures that pacing.
//!
//! [`FxTick`] is the same frame outside the harness, for the scenes'
//! allocation rows (`render/fx/<scene>/<backend>/{own,wgpu}`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::anim::Curve;
use kui_core::band::{MAX_WINDOW_EMITTERS, MAX_WINDOW_PARTICLES};
use kui_core::layout::{Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{Config, Phases};
use kui_records::{DeltaCapacity, FrameDelta, PresentTime, RowIndex};
use kui_render::{
    DeviceOptions, DeviceShared, Outcome, RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON, RUBBER};
use kui_widgets::fx::{
    Ambient, AmbientKind, Anchor, Blend, EffectRecipe, EffectSet, Emitter, FX_LIFE_MS,
    FX_PARTICLES, Sprite, States, build_emitter_rec, cue_slot,
};
use kui_widgets::theme::Token;
use kui_widgets::{Button, ButtonBody, Component, Cue, Feel, Finish, Look, Part, Theme, Ui};

use super::quads::{self, SCALE};
use crate::counters::Region;
use crate::gpu::OpenError;
use crate::harness::{FrameCx, OpenCx, Scene, SceneEntry};

/// One refresh of a 120 Hz display, in nanoseconds.
const TICK_NS: u64 = 8_333_333;

/// The first planned time: an uptime past a minute, so the stamps' 64-bit
/// split is exercised.
const T0_NS: u64 = 90_000_000_000;

/// Frames between two plays of one key's burst: inside [`FX_LIFE_MS`] (144
/// frames at 120 Hz), so each burst is restarted before it expires.
pub const REPLAY_FRAMES: u64 = 140;

/// Drifting keys in `fx/ambient_drift_4`.
const DRIFTS: usize = 4;

/// A key's size in the grid, in points.
const KEY: Size = Size::new(160.0, 96.0);

/// The burst every burst scene plays: 64 particles over the cue budget's
/// whole life, within its reach.
static BURST_64: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Burst {
        count: FX_PARTICLES,
        speed: [30.0, 90.0],
        cone: [0.0, 360.0],
        gravity: 40.0,
        drag: 2.4,
        size: [16.0, 4.0],
        fade: Curve::EaseOut,
        token: Token::Accent,
        blend: Blend::Add,
        shape: Sprite::Dot,
    }],
    life_ms: FX_LIFE_MS,
    anchor: Anchor::Center,
    reach: 96.0,
};

/// The drift `fx/ambient_drift_4`'s keys play at rest: 16 particles a
/// 2.4 s period.
static DRIFT: Ambient = Ambient {
    when: States::IDLE,
    kind: AmbientKind::Drift {
        emitter: Emitter::Burst {
            count: 16,
            speed: [8.0, 22.0],
            cone: [240.0, 300.0],
            gravity: -6.0,
            drag: 1.2,
            size: [10.0, 3.0],
            fade: Curve::EaseOut,
            token: Token::Accent,
            blend: Blend::Add,
            shape: Sprite::Dot,
        },
        period_ms: 2_400,
        anchor: Anchor::Center,
        reach: 48.0,
    },
};

static DRIFT_FX: EffectSet = EffectSet::NONE.ambient(&DRIFT);

/// Soft Rubber with a drift on its Neutral key.
static DRIFT_FEEL: Feel = RUBBER
    .derive("bench drift")
    .fx(Part::Key, Finish::Neutral, &DRIFT_FX);

const _: () = assert!(BURST_64.fits());
const _: () = assert!(DRIFT.fits());
const _: () = assert!(DRIFT_FEEL.fits());
const _: () = assert!(
    MAX_WINDOW_EMITTERS as u32 * FX_PARTICLES as u32 == MAX_WINDOW_PARTICLES,
    "fx/budget_full fills the band"
);

/// Registered overlay-band effect scenes.
pub static SCENES: &[SceneEntry] = &[
    SceneEntry {
        name: "fx/burst_1",
        about: "one key's 64-particle overlay-band burst on a window's phases, stamped by the band, composited at a fixed 120 Hz",
        open: |cx| open(cx, FxKind::Burst1),
    },
    SceneEntry {
        name: "fx/budget_full",
        about: "the whole band budget: 64 keys' 64-particle bursts (4,096 sprites <= 16 pt), staggered starts, composited at a fixed 120 Hz",
        open: |cx| open(cx, FxKind::BudgetFull),
    },
    SceneEntry {
        name: "fx/ambient_drift_4",
        about: "four keys' drifts started by their own Props: a drift's cost per frame at a fixed 120 Hz (the product paces loops by perceptual step)",
        open: |cx| open(cx, FxKind::AmbientDrift4),
    },
];

/// Which scene an [`FxTick`] draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FxKind {
    /// `fx/burst_1`.
    Burst1,
    /// `fx/budget_full`.
    BudgetFull,
    /// `fx/ambient_drift_4`.
    AmbientDrift4,
}

impl FxKind {
    /// Every scene, in report order.
    pub const ALL: [Self; 3] = [Self::Burst1, Self::BudgetFull, Self::AmbientDrift4];

    /// The scene's name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Burst1 => "fx/burst_1",
            Self::BudgetFull => "fx/budget_full",
            Self::AmbientDrift4 => "fx/ambient_drift_4",
        }
    }

    const fn keys(self) -> usize {
        match self {
            Self::Burst1 => 1,
            Self::BudgetFull => MAX_WINDOW_EMITTERS,
            Self::AmbientDrift4 => DRIFTS,
        }
    }

    const fn cols(self) -> usize {
        match self {
            Self::Burst1 => 1,
            Self::BudgetFull => 8,
            Self::AmbientDrift4 => 2,
        }
    }

    const fn plays_bursts(self) -> bool {
        !matches!(self, Self::AmbientDrift4)
    }

    const fn feel(self) -> &'static Feel {
        match self {
            Self::Burst1 | Self::BudgetFull => &RUBBER,
            Self::AmbientDrift4 => &DRIFT_FEEL,
        }
    }
}

/// The window's phases for one scene and the band side of each frame: the
/// renderer-free half of [`FxTick`].
pub struct FxPhases {
    phases: Phases,
    delta: FrameDelta,
    keys: Vec<NodeId>,
    kind: FxKind,
    t0: Instant,
    tick: u64,
}

impl FxPhases {
    /// The keys built and laid out, their first frame (FULL) recorded into
    /// [`Self::delta`].
    ///
    /// # Panics
    ///
    /// When the grid does not mount its keys.
    #[must_use]
    pub fn new(kind: FxKind) -> Self {
        let config = Config {
            nodes: 4 * kind.keys() + 64,
            rows: 3 * kind.keys() + 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(quads::TARGET.0, quads::TARGET.1, SCALE);
        let theme = Theme::new(DARK_TITANIUM, PERSIMMON, kind.feel());
        let themes = theme.install(&mut unrooted.lease());
        let mut phases = unrooted.root(themes.root(Grid {
            keys: kind.keys(),
            cols: kind.cols(),
        }));
        let t0 = Instant::now();
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        delta.target = PresentTime { host_ns: T0_NS };
        phases.frame_sampled(true, t0, &mut delta);
        let keys = keys_of(&phases);
        assert_eq!(keys.len(), kind.keys(), "the grid mounts its keys");
        Self {
            phases,
            delta,
            keys,
            kind,
            t0,
            tick: 0,
        }
    }

    /// The last frame's delta.
    #[must_use]
    pub const fn delta(&self) -> &FrameDelta {
        &self.delta
    }

    /// One frame: the bursts due played on their keys, then the frame
    /// sampled one 120 Hz refresh on, into [`Self::delta`] (reset first).
    pub fn frame(&mut self) {
        self.tick += 1;
        if self.kind.plays_bursts() {
            self.play_due();
        }
        let at_ns = self.tick * TICK_NS;
        self.delta.reset();
        self.delta.target = PresentTime {
            host_ns: T0_NS + at_ns,
        };
        self.phases.frame_sampled(
            false,
            self.t0 + Duration::from_nanos(at_ns),
            &mut self.delta,
        );
    }

    /// Play each key whose turn this frame is (key `i` when the frame is
    /// `i * REPLAY_FRAMES / keys` into the cycle, the first frame being
    /// 0, so key 0 bursts on it and the band has work from then on) as a
    /// press cue plays its burst: through `Lease::band`, on the key's
    /// origin row, with no start.
    fn play_due(&mut self) {
        let count = self.keys.len() as u64;
        let phase = (self.tick - 1) % REPLAY_FRAMES;
        let mut lease = self.phases.lease();
        for (i, &node) in self.keys.iter().enumerate() {
            if i as u64 * REPLAY_FRAMES / count != phase {
                continue;
            }
            let row = lease
                .origin_row(node)
                .and_then(|p| RowIndex::new(p.index()).ok())
                .expect("a key draws on its origin row");
            let seed = 0x9e37_79b1_u32.wrapping_mul(i as u32 + 1);
            let rec = build_emitter_rec(
                &BURST_64.emitters[0],
                &BURST_64,
                Look::BARE,
                KEY,
                None,
                row,
                seed,
            )
            .expect("the burst builds");
            assert!(
                lease.band().play(node, cue_slot(Cue::PressIn, 0), rec),
                "the band takes the burst"
            );
        }
    }
}

/// The scene's frame outside the harness: [`FxPhases`]' frame, applied,
/// rendered, composited, submitted and noted.
pub struct FxTick {
    shared: Arc<DeviceShared>,
    window: WindowRenderer,
    target: RetainedTarget,
    drawable: wgpu::Texture,
    phases: FxPhases,
    last: Option<wgpu::SubmissionIndex>,
}

impl FxTick {
    /// The window for `kind` on `shared`, its first frame drawn whole and
    /// complete, then one [`REPLAY_FRAMES`] cycle of frames, so every key
    /// has played and the band is in its steady state.
    ///
    /// # Panics
    ///
    /// When the first frame does not draw whole, or the cycle draws no band.
    #[must_use]
    pub fn new(shared: &Arc<DeviceShared>, kind: FxKind) -> Self {
        let phases = FxPhases::new(kind);
        let config = WindowConfig {
            max_quads: 16 * 1024,
            max_lines: 1024,
            max_glyphs: 1024,
            max_rows: 4096,
            max_segments: 4096,
            scale: SCALE,
            ..WindowConfig::default()
        };
        let mut window = WindowRenderer::new(shared, config);
        let target = RetainedTarget::new(shared, quads::TARGET.0, quads::TARGET.1);
        window.apply(phases.delta());
        assert_eq!(window.render(&target).outcome, Outcome::Full);
        while !window.poll_completion() {
            std::thread::yield_now();
        }
        let drawable = shared.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("fx scene drawable"),
            size: wgpu::Extent3d {
                width: quads::TARGET.0,
                height: quads::TARGET.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: RetainedTarget::FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let mut tick = Self {
            shared: Arc::clone(shared),
            window,
            target,
            drawable,
            phases,
            last: None,
        };
        for _ in 0..REPLAY_FRAMES {
            tick.wait();
            tick.frame();
        }
        assert!(tick.window.has_band(), "{} draws its band", kind.name());
        tick
    }

    /// One frame: the phases' frame, apply and render
    /// (`IdenticalComposite`), composite, submit, note.
    ///
    /// # Panics
    ///
    /// When the frame redraws the retained target or owes no band
    /// composite: it measured something else.
    pub fn frame(&mut self) {
        self.tick(None);
    }

    /// [`Self::frame`], its composite timed and its submit bracketed by
    /// `cx` when the harness runs it.
    fn tick(&mut self, mut cx: Option<&mut FrameCx<'_>>) {
        self.phases.frame();
        self.window.apply(self.phases.delta());
        let report = self.window.render(&self.target);
        assert_eq!(
            report.outcome,
            Outcome::IdenticalComposite,
            "the keys rest: no retained redraw"
        );
        assert!(
            self.window.has_band_work(),
            "the band owes its composite every frame"
        );
        if let Some(cx) = cx.as_deref_mut() {
            cx.mark("phases+render");
        }
        let mut encoder = {
            let _wgpu = Region::Wgpu.enter();
            self.shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("fx tick"),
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

    /// Blocks until the last frame's submission completes.
    ///
    /// # Panics
    ///
    /// When it does not complete in 10 s, or the device was lost.
    pub fn wait(&mut self) {
        let _wgpu = Region::Wgpu.enter();
        if let Some(index) = self.last.take() {
            self.shared
                .wait(&index, Duration::from_secs(10))
                .unwrap_or_else(|error| panic!("an fx tick did not complete: {error}"));
            assert!(
                !self.shared.is_lost(),
                "an fx tick completed on a lost device"
            );
        }
    }
}

fn open(cx: &OpenCx, kind: FxKind) -> Result<Box<dyn Scene>, OpenError> {
    let (retained, drawable) = (cx.retained, cx.drawable);
    if (retained.width, retained.height) != quads::TARGET
        || (drawable.width, drawable.height) != quads::TARGET
        || retained.format != RetainedTarget::FORMAT
        || drawable.format != RetainedTarget::FORMAT
    {
        return Err(OpenError::Other(format!(
            "the fx scenes draw kui-render's retained target at {} x {} onto a drawable of the \
             same size, both {:?}",
            quads::TARGET.0,
            quads::TARGET.1,
            RetainedTarget::FORMAT
        )));
    }
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .map_err(|error| OpenError::NoAdapter(error.to_string()))?;
    Ok(Box::new(FxScene(FxTick::new(&shared, kind))))
}

struct FxScene(FxTick);

impl Scene for FxScene {
    fn passes(&self) -> &'static [&'static str] {
        &["composite+fx"]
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

/// The scene's keys: `keys` rubber keys of [`KEY`] in rows of `cols`.
#[derive(PartialEq)]
struct Grid {
    keys: usize,
    cols: usize,
}

impl Component for Grid {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(24.0).show(|ui| {
            for row in 0..self.keys.div_ceil(self.cols) {
                ui.row().key(row as u64).gap(24.0).show(|ui| {
                    for i in row * self.cols..((row + 1) * self.cols).min(self.keys) {
                        ui.sized(SizedBox::fixed(KEY)).key(i as u64).show(|ui| {
                            ui.add(Button::new(()));
                        });
                    }
                });
            }
        });
    }
}

/// The window's keys in mount order.
fn keys_of(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut stack = vec![phases.root()];
    let mut found = Vec::new();
    while let Some(id) = stack.pop() {
        if phases.body::<ButtonBody<()>>(id).is_some() {
            found.push(id);
        }
        if let Some(children) = nodes.children(id) {
            let kids: Vec<NodeId> = children.iter().collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use kui_records::{EmitterRec, KindId, Layer};

    use super::*;
    use crate::scenes;

    /// The band's records in `delta`, if it published them.
    fn band_records(delta: &FrameDelta) -> Option<Vec<EmitterRec>> {
        let seg = delta
            .segments()
            .iter()
            .find(|seg| seg.layer == Layer::Overlay)?;
        let mut out = Vec::new();
        for run in delta.runs_of(seg) {
            assert_eq!(run.kind, KindId::Emitter);
            out.extend_from_slice(delta.run_records::<EmitterRec>(run).expect("emitter run"));
        }
        Some(out)
    }

    #[test]
    fn the_fx_scenes_are_registered_once() {
        for kind in FxKind::ALL {
            let named = scenes::all()
                .filter(|entry| entry.name == kind.name())
                .count();
            assert_eq!(named, 1, "{}", kind.name());
        }
    }

    /// Every record the scenes draw was stamped by the band table at the
    /// planned time of the frame that played it: staggered for the full
    /// budget, which then holds all 4,096 particles; the drifts loop with
    /// their 2.4 s period.
    #[test]
    fn the_band_stamps_every_record_the_scenes_draw() {
        let mut budget = FxPhases::new(FxKind::BudgetFull);
        let mut starts = Vec::new();
        for _ in 0..REPLAY_FRAMES {
            budget.frame();
            if let Some(recs) = band_records(budget.delta()) {
                starts = recs.iter().map(EmitterRec::start_time_ns).collect();
            }
        }
        assert_eq!(starts.len(), MAX_WINDOW_EMITTERS, "every key bursts");
        assert!(
            starts.iter().all(|&ns| ns > T0_NS),
            "core stamped each start"
        );
        starts.sort_unstable();
        starts.dedup();
        assert!(
            starts.len() > MAX_WINDOW_EMITTERS / 2,
            "the starts are staggered, not one instant: {starts:?}"
        );
        let band = budget.phases.lease().band().stats();
        assert_eq!(band.live_particles, MAX_WINDOW_PARTICLES);
        assert_eq!(band.skipped_over_budget, 0);

        let mut drift = FxPhases::new(FxKind::AmbientDrift4);
        let mut recs = band_records(drift.delta());
        if recs.is_none() {
            drift.frame();
            recs = band_records(drift.delta());
        }
        let recs = recs.expect("the drifts publish");
        assert_eq!(recs.len(), DRIFTS);
        for rec in &recs {
            assert!(rec.is_looping());
            assert!((rec.ambient_period_s() - 2.4).abs() < 1e-6);
            assert!(rec.start_time_ns() >= T0_NS, "core stamped the drift");
        }
    }
}
