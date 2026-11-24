//! `kui-first-light`'s flags: one measured arm per run.
//!
//! There is no present-mode or frame-latency flag: kui-host's window
//! surface presents vsync'd (Fifo) on every display, with the drawables
//! its pacer wants there (three on a fixed-rate display of 150 Hz or more,
//! two elsewhere; the `--drawables` window arm sets another count), and
//! refuses a layer that does not read display sync on.
//! KUI never tears (owner decision 2026-11-19).

use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use clap::{Parser, ValueEnum};
use kui_host::graphics::GpuEndSource;

/// How the first frame reaches the screen. In both, kui-host's window loop
/// builds and presents it after the first not-occluded report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum FirstFrame {
    /// The window animates open.
    AsNow,
    /// The window's open animation is off
    /// (`NSWindowAnimationBehaviorNone`).
    AnimationOff,
}

/// The pacer's plan, a window arm (kui-frame's `PacePlan`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum PacePlanArm {
    /// The product (ADR-050): each frame is called E plus its predicted
    /// GPU time before its target, with the margin E learned from the
    /// frames' GPU ends.
    GpuEnd,
    /// The call-lead plan before ADR-050: each frame is called m before
    /// its target, with m learned from the present calls.
    Call,
    /// The one-sided fallback: m plus max(0, g_hat - g_ref).
    OneSided,
}

/// Where kui-host reads each frame's GPU end, a window arm (kui-host's
/// `GpuEndSource`; F-253).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum GpuEndArm {
    /// The product before F-253's window run, an arm now: an empty
    /// sentinel committed on wgpu's Metal queue right after each frame's
    /// submit.
    Sentinel,
    /// The product (kui-host's `GpuEndSource::DEFAULT` with its
    /// `wgpu-frame-end` feature, on by default): the Metal command buffers
    /// the frame's submit recorded, which KUI's wgpu-core patch hands over.
    /// No sentinel, and a frame that hands none over gets no G-time.
    #[default]
    FrameEnd,
}

impl GpuEndArm {
    /// The surface's source for this arm.
    pub const fn source(self) -> GpuEndSource {
        match self {
            Self::Sentinel => GpuEndSource::Sentinel,
            Self::FrameEnd => GpuEndSource::FrameEnd,
        }
    }
}

/// The largest `--pace-judge-rank`: kui-frame's `JUDGE_RANK_MAX`, which
/// the window module pins it to at compile time.
pub const PACE_JUDGE_RANK_MAX: u8 = 8;

/// A GPU-end source's name in the run's files: the `--gpu-end` value that
/// selects it.
pub const fn gpu_end_name(source: GpuEndSource) -> &'static str {
    match source {
        GpuEndSource::Sentinel => "sentinel",
        GpuEndSource::PreEncodedSentinel => "pre-encoded-sentinel",
        GpuEndSource::FrameEnd => "frame-end",
    }
}

/// What the window draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Scene {
    /// The bars and the crosshair.
    Bars,
    /// The glyph read's scroll through text the atlas has never seen
    /// (`first_light::glyph_scene`; feature `first-light-glyphs`).
    GlyphsScroll,
    /// The glyph read's key echo: an ASCII glyph, then one never shown
    /// before, appended every [`ECHO_MS`] (feature `first-light-glyphs`).
    GlyphsEcho,
}

/// What makes the echo's edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum EchoArm {
    /// The core edits at its own due times (a timer wake): the stamp is
    /// the due time. It gives the fresh-minus-ASCII difference.
    Scripted,
    /// A thread posts a key press through the window's own event channel
    /// at each due time, stamped at the post: the product's input, wake and
    /// scheduling path, all but the OS's delivery to winit.
    Input,
}

/// The echo's edits are this many ms apart, plus a jitter of up to one
/// refresh period (seeded by `--jitter-seed`, or [`ECHO_JITTER_SEED`]).
pub const ECHO_MS: u64 = 250;
/// The product's first-use wait (`WindowConfig::default`), µs.
pub const PRODUCT_FIRST_USE_WAIT_US: u64 = 250;
/// The echo's jitter seed when `--jitter-seed` gives none: the echo always
/// jitters its edits, so they do not all fall at one phase of the refresh.
pub const ECHO_JITTER_SEED: u64 = 1;

/// A window's content size in logical points, `WxH`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

impl FromStr for Size {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (width, height) = text
            .split_once('x')
            .ok_or_else(|| format!("size `{text}` is not WxH"))?;
        let parse = |v: &str| {
            v.parse::<f64>()
                .ok()
                .filter(|v| (64.0..=16384.0).contains(v))
                .ok_or_else(|| format!("size `{text}`: each side is 64 to 16384 points"))
        };
        Ok(Self {
            width: parse(width)?,
            height: parse(height)?,
        })
    }
}

/// One run.
#[derive(Clone, Debug, PartialEq, Parser)]
#[command(
    name = "kui-first-light",
    about = "First light: live bars and a pointer crosshair drawn through kui-render in a raw \
             winit window, with each frame's presented time. Moves nothing itself: the pointer \
             is driven from outside or by hand."
)]
pub struct Args {
    /// The display to open on, by its system id (`CGDirectDisplayID`);
    /// the main display without it.
    #[arg(long)]
    pub display: Option<u32>,
    /// The refusal proof: put the window on this display while the run is
    /// checked against `--display` (such a run must be refused).
    #[arg(long, hide = true)]
    pub place_on: Option<u32>,
    /// How long the run lasts after the window shows.
    #[arg(long, default_value_t = 10.0)]
    pub seconds: f64,
    /// Where the frame file and the summary go
    /// (`<dir>/<name>-frames.json`, `<dir>/<name>-summary.json`).
    #[arg(long)]
    pub frames_out: Option<PathBuf>,
    /// The run's name in its file names (`<cell>-r<N>` for repeats).
    #[arg(long, default_value = "first-light")]
    pub name: String,
    /// The bars change every this many ms; 0 never; 1 on every tick (a
    /// frame each refresh, so the link never idles).
    #[arg(long, default_value_t = 50)]
    pub bars_ms: u64,
    /// The bars change only in bursts, this many ms of idle apart (frames
    /// after idle).
    #[arg(long)]
    pub idle_burst_ms: Option<u64>,
    /// Frames in each burst.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub burst_frames: u32,
    /// Each burst changes the bars on every frame for this many ms instead
    /// of `--burst-frames` frames (the rest-then-move scene: with
    /// `--idle-burst-ms 2000 --burst-ms 2000`, 2 s still, then 2 s of a
    /// change every refresh, repeated).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=60_000))]
    pub burst_ms: Option<u64>,
    /// Each idle between bursts gets a jitter of 0 to one refresh period of
    /// the window's display, drawn from a generator with this seed, so the
    /// change falls at every phase of the refresh grid (without it each
    /// idle counts from the last burst's start, which the pacer put on the
    /// grid: the same phase every time). The glyph echo's edits always
    /// jitter: with this seed, or [`ECHO_JITTER_SEED`].
    #[arg(long)]
    pub jitter_seed: Option<u64>,
    /// A window arm, not the product: the layer gets this many drawables
    /// whatever the pacer asks for (the pacer still plans for its own
    /// count).
    #[arg(long, value_parser = clap::value_parser!(u32).range(2..=3))]
    pub drawables: Option<u32>,
    /// A window arm, not the product: the link is never stopped once it
    /// started, so the display link's preferred frame-rate range stays in
    /// force through idle.
    #[arg(long)]
    pub keep_link: bool,
    /// A window arm: the pacer's plan (`gpu-end` is the product).
    #[arg(long, value_enum, default_value_t = PacePlanArm::GpuEnd)]
    pub pace_plan: PacePlanArm,
    /// A window arm, not the product: on the `call` and `one-sided` plans
    /// the pacer plans every frame with this reserve m, in µs, instead of
    /// the one it learns.
    #[arg(long, value_name = "US", value_parser = clap::value_parser!(u64).range(0..=8_000))]
    pub pace_fixed_m_us: Option<u64>,
    /// A window arm, not the product: on the `gpu-end` plan the pacer plans
    /// every frame with this margin E, in µs, instead of the one it learns.
    /// E may be negative (the GPU's end is then planned after the target's
    /// latch less the call's own lead).
    #[arg(
        long,
        value_name = "US",
        allow_negative_numbers = true,
        value_parser = clap::value_parser!(i64).range(-8_000..=8_000)
    )]
    pub pace_fixed_e_us: Option<i64>,
    /// A window arm (F-281), not the product: on the `gpu-end` plan the
    /// judge compares a late frame with the clean GPU end lead of this
    /// rank, counted from the least, over the last 600 frames, 1 to 8.
    /// Without it the display's rank holds: 1 up to 120 Hz adaptive or
    /// 75 Hz fixed, 6 above.
    #[arg(
        long,
        value_name = "RANK",
        value_parser = clap::value_parser!(u8).range(1..=i64::from(PACE_JUDGE_RANK_MAX))
    )]
    pub pace_judge_rank: Option<u8>,
    /// A window arm, not the product: every frame ends with a
    /// load-and-store pass on the drawable after its copy, timestamped on
    /// the GPU at its start and end, and each frame's record gets the
    /// pass's times (`trail_begin_ns`, `trail_end_ns`), resolved after the
    /// run. Without the device's timestamp queries the run says so and
    /// records none.
    #[arg(long)]
    pub trailing_pass: bool,
    /// A window arm (F-253): where each frame's GPU end is read, which the
    /// GPU-end plan learns E from and each record's `gpu_cost_ns` carries
    /// (`frame-end` is the product). The run's meta names the source the
    /// surface took (`gpu_end`), and its end record (`gpu_end`) the frames
    /// that gave no G-time.
    #[arg(long, value_enum, default_value_t = GpuEndArm::FrameEnd)]
    pub gpu_end: GpuEndArm,
    /// How the first frame reaches the screen.
    #[arg(long, value_enum, default_value_t = FirstFrame::AsNow)]
    pub first_frame: FirstFrame,
    /// The compositor's reserve: a frame reaches a refresh when its present
    /// call is at least this many ms before it (its target is the first
    /// refresh at or after both its start and its present call plus this).
    #[arg(long, default_value_t = 0.0)]
    pub reach_ms: f64,
    /// The window's content size in points.
    #[arg(long, default_value = "1512x917")]
    pub size: Size,
    /// Run with the screen locked (the preflight refuses it otherwise). The
    /// window never shows then, so the run is refused at its end.
    #[arg(long)]
    pub allow_locked: bool,
    /// A second window, the load, on this display (by its system id): the
    /// same scene with its bars changing on every refresh, so it presents
    /// a whole redraw at that display's rate. It opens and shows before the
    /// measured window and ends with it. Both draw through the one device,
    /// so each window's submits and polls can wait out the other's under
    /// the device's maintain lock; both windows' files count those waits.
    /// Its files are the run's with `-load` after the name.
    #[arg(long)]
    pub load_display: Option<u32>,
    /// The load window's content size in points, cut to its display.
    #[arg(long, default_value = "2560x1440")]
    pub load_size: Size,
    /// What the measured window draws (the load always draws the bars).
    #[arg(long, value_enum, default_value_t = Scene::Bars)]
    pub scene: Scene,
    /// A glyph scene's first-use wait, µs (0 never waits: every new glyph
    /// is one frame late).
    #[arg(long, default_value_t = PRODUCT_FIRST_USE_WAIT_US)]
    pub first_use_wait_us: u64,
    /// What makes the echo's edits.
    #[arg(long, value_enum, default_value_t = EchoArm::Scripted)]
    pub echo_arm: EchoArm,
    /// A glyph scene's atlas heap, MB, cut to what the device can bind:
    /// the scroll's new glyphs outgrow the product's 4 MB in seconds, and
    /// the atlas has no eviction yet.
    #[arg(long, default_value_t = 128, value_parser = clap::value_parser!(u64).range(1..=4096))]
    pub glyph_heap_mb: u64,
}

impl Args {
    /// Parse `argv` (its first item is the program) and check the values
    /// clap cannot.
    pub fn parse_from_checked<I, T>(argv: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = T>,
        T: Into<std::ffi::OsString> + Clone,
    {
        let parsed = Self::try_parse_from(argv).map_err(|error| error.to_string())?;
        parsed.check()?;
        Ok(parsed)
    }

    fn check(&self) -> Result<(), String> {
        if !(self.seconds > 0.0 && self.seconds <= 3600.0) {
            return Err(format!("--seconds {} is not in (0, 3600]", self.seconds));
        }
        if !(0.0..50.0).contains(&self.reach_ms) {
            return Err(format!("--reach-ms {} is not in [0, 50)", self.reach_ms));
        }
        if self.idle_burst_ms == Some(0) {
            return Err("--idle-burst-ms must be above 0".to_owned());
        }
        self.check_glyphs()?;
        if self.idle_burst_ms.is_none() {
            let echo = self.scene == Scene::GlyphsEcho;
            for (given, flag) in [
                (self.burst_ms.is_some(), "--burst-ms"),
                (self.jitter_seed.is_some() && !echo, "--jitter-seed"),
            ] {
                if given {
                    return Err(format!("{flag} needs --idle-burst-ms"));
                }
            }
        }
        if self.pace_fixed_m_us.is_some() && self.pace_plan == PacePlanArm::GpuEnd {
            return Err("--pace-fixed-m-us needs --pace-plan call or one-sided".to_owned());
        }
        if self.pace_fixed_e_us.is_some() && self.pace_plan != PacePlanArm::GpuEnd {
            return Err("--pace-fixed-e-us needs --pace-plan gpu-end".to_owned());
        }
        if self.pace_judge_rank.is_some() && self.pace_plan != PacePlanArm::GpuEnd {
            return Err("--pace-judge-rank needs --pace-plan gpu-end".to_owned());
        }
        if self.name.is_empty() || self.name.contains(['/', '\\']) {
            return Err(format!("--name `{}` must be a plain file stem", self.name));
        }
        if let Some(load) = self.load_display {
            if self.display == Some(load) {
                return Err(format!(
                    "--load-display {load} is the measured window's display"
                ));
            }
            if self.place_on.is_some() {
                return Err("--load-display does not go with the refusal proof".to_owned());
            }
        }
        Ok(())
    }

    /// The load window's run, when there is one: on `--load-display` at
    /// `--load-size`, a bar change on every refresh, the product's
    /// drawables, link, pace plan, judge rank and GPU end, no trailing
    /// pass, and the run's name with `-load` after it. The load stays the
    /// same work across a run's arms.
    pub fn load(&self) -> Option<Self> {
        let display = self.load_display?;
        Some(Self {
            display: Some(display),
            place_on: None,
            name: format!("{}-load", self.name),
            bars_ms: 1,
            idle_burst_ms: None,
            burst_frames: 1,
            burst_ms: None,
            jitter_seed: None,
            drawables: None,
            keep_link: false,
            pace_plan: PacePlanArm::GpuEnd,
            pace_fixed_m_us: None,
            pace_fixed_e_us: None,
            pace_judge_rank: None,
            trailing_pass: false,
            gpu_end: GpuEndArm::FrameEnd,
            reach_ms: 0.0,
            size: self.load_size,
            load_display: None,
            // The load always draws the bars, so it posts no key presses.
            scene: Scene::Bars,
            echo_arm: EchoArm::Scripted,
            // The measured run's, named one by one: a new field fails to
            // build here until its load policy is chosen.
            seconds: self.seconds,
            frames_out: self.frames_out.clone(),
            first_frame: self.first_frame,
            allow_locked: self.allow_locked,
            load_size: self.load_size,
            first_use_wait_us: self.first_use_wait_us,
            glyph_heap_mb: self.glyph_heap_mb,
        })
    }

    /// The run's length.
    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.seconds)
    }

    /// The fixed m or E the pacer plans with, in ns, signed; `None`: the
    /// one it learns.
    pub fn pace_fixed_lead_ns(&self) -> Option<i64> {
        self.pace_fixed_e_us
            .or_else(|| {
                self.pace_fixed_m_us
                    .map(|m| i64::try_from(m).unwrap_or(i64::MAX))
            })
            .map(|us| us.saturating_mul(1_000))
    }

    /// The reach, in ns.
    pub fn reach_ns(&self) -> u64 {
        (self.reach_ms * 1e6).round() as u64
    }

    /// A glyph scene's first-use wait.
    pub const fn first_use_wait(&self) -> Duration {
        Duration::from_micros(self.first_use_wait_us)
    }

    /// The echo's jitter seed: `--jitter-seed`, or [`ECHO_JITTER_SEED`].
    pub fn echo_jitter_seed(&self) -> u64 {
        self.jitter_seed.unwrap_or(ECHO_JITTER_SEED)
    }

    /// The glyph scenes' flags: a glyph scene needs its build, and takes
    /// none of the bars' idle-burst flags; the input arm is the echo's.
    fn check_glyphs(&self) -> Result<(), String> {
        if self.scene != Scene::Bars && !cfg!(feature = "first-light-glyphs") {
            return Err(
                "the glyph scenes need the `first-light-glyphs` build (the raster worker and the \
                 renderer's `metrics`)"
                    .to_owned(),
            );
        }
        if self.first_use_wait_us > 100_000 {
            return Err(format!(
                "--first-use-wait-us {} is over 100 ms",
                self.first_use_wait_us
            ));
        }
        let bursts = self.idle_burst_ms.is_some() || self.burst_ms.is_some();
        if self.scene != Scene::Bars && (bursts || self.burst_frames != 1) {
            return Err("the idle-burst flags shape the bars only".to_owned());
        }
        if self.echo_arm == EchoArm::Input && self.scene != Scene::GlyphsEcho {
            return Err("--echo-arm input needs --scene glyphs-echo".to_owned());
        }
        Ok(())
    }
}
