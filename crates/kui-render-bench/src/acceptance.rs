//! The renderer's acceptance run: each grid scene's phases, paced at
//! 120 Hz, back to back or fenced, with the numbers its plan asks for, one
//! line each.
//!
//! The run is headless: it draws into a retained texture and opens no
//! window. Without an adapter it prints the `NO GPU ADAPTER` banner, writes
//! no rows and exits 2.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_records::FrameDelta;
use kui_render::regions::AllocRegion;
use kui_render::{
    Counters, DeviceOptions, DeviceShared, RetainedTarget, WindowConfig, WindowRenderer,
};

use crate::counters::Snapshot as AllocSnapshot;
use crate::scenes::lines::LineGrid;
use crate::scenes::quads::{self, GridSize, Phase, QuadGrid, QuadStyle};
use crate::scenes::{MakeGrid, SceneGrid};

/// The frame period at 120 Hz.
pub const PERIOD: Duration = Duration::from_nanos(8_333_333);
/// Frames run before a phase's sample.
pub const WARMUP: u32 = 60;
/// Pass timestamps kept: more than a phase's frames.
const GPU_TIMING_FRAMES: u32 = 2048;

/// How frames are spaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pacing {
    /// One frame per [`PERIOD`] slot, sleeping until the slot. A frame
    /// that ends past the next slot skips it, as a display-paced app does,
    /// so frames never bunch up after a late one (counted `late_frames`).
    Paced,
    /// As [`Self::Paced`], spinning until the slot: the same spacing with
    /// the thread kept running, which separates the cost of waking a
    /// sleeping thread from the frame's own work.
    PacedSpin,
    /// Each frame as soon as the last is submitted.
    BackToBack,
    /// Each frame once the last has completed: every frame writes in place,
    /// so allocation counts repeat exactly.
    Fenced,
}

impl Pacing {
    /// The name in reports.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Paced => "paced",
            Self::PacedSpin => "paced_spin",
            Self::BackToBack => "back_to_back",
            Self::Fenced => "fenced",
        }
    }
}

/// The 50th and 99th percentiles of a sample.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Spread {
    /// The median.
    pub p50: f64,
    /// The 99th percentile.
    pub p99: f64,
}

impl Spread {
    fn of(values: &mut [f64]) -> Option<Self> {
        if values.is_empty() {
            return None;
        }
        values.sort_by(f64::total_cmp);
        let at = |q: usize| values[(values.len() * q / 100).min(values.len() - 1)];
        Some(Self {
            p50: at(50),
            p99: at(99),
        })
    }
}

impl std::fmt::Display for Spread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.2}/{:.2}", self.p50, self.p99)
    }
}

/// One phase's numbers, over its measured frames.
#[derive(Debug, Clone, PartialEq)]
pub struct PhaseReport {
    /// The scene's family: `quads`, `rrect` or `lines`.
    pub family: &'static str,
    /// The scene's size.
    pub scene: &'static str,
    /// The phase.
    pub phase: Phase,
    /// The spacing.
    pub pacing: Pacing,
    /// The window's upload route.
    pub route: &'static str,
    /// Frames measured.
    pub frames: u32,
    /// Draw calls in the last frame.
    pub draws: u32,
    /// Instances drawn in the last frame.
    pub instances: u32,
    /// Record bytes the deltas carried.
    pub written_bytes: u64,
    /// Bytes the renderer uploaded: in place, staged or queue-written.
    pub uploaded_bytes: u64,
    /// Allocations in the renderer's own region.
    pub own_allocs: u64,
    /// Allocations inside wgpu calls.
    pub wgpu_allocs: u64,
    /// `apply` (the upload step), µs.
    pub apply_us: Spread,
    /// The completion check, apply, encode and submit, µs.
    pub frame_cpu_us: Spread,
    /// The completion check (`begin_frame`), µs.
    pub poll_us: Spread,
    /// Allocations in any region during the completion checks.
    pub poll_allocs: u64,
    /// Frames that staged a write.
    pub frames_staged: u64,
    /// Paced frames that ended past the next slot, so the next frame took
    /// the slot after it.
    pub late_frames: u64,
    /// Waits for the GPU on the upload path, and their total µs.
    pub upload_waits: u64,
    /// The waits' total, µs.
    pub upload_wait_us: u64,
    /// Waits for a staging-ring region, the GPU three submissions behind
    /// (back-pressure, apart from the upload waits), and their total µs.
    pub ring_waits: u64,
    /// The ring waits' total, µs.
    pub ring_wait_us: u64,
    /// GPU time of the frame's pass, ms, when timestamps are offered: the
    /// last `frames` readings, so each invalid pair below moves the sample
    /// one frame into the warmup.
    pub gpu_ms: Option<Spread>,
    /// Frames of the phase (warmup included) whose timestamp pair gave no
    /// reading: a zero tick, or an end not after its begin.
    pub gpu_invalid: u64,
    /// The one-minute load average after the phase.
    pub load: Option<f64>,
    /// Blocks moved to a new size class.
    pub moves: u64,
    /// The store's structural passes per changed segment, in µs; only with
    /// the `metrics` feature.
    pub structure_us: Option<Spread>,
    /// Building the draw list per frame (the re-sort and the walk of every
    /// live segment after a structural change), in µs; only with the
    /// `metrics` feature.
    pub draw_list_us: Option<Spread>,
    /// The store's live and high-water bytes after the phase.
    pub live_bytes: u64,
    pub high_water_bytes: u64,
    /// The most bytes the store held in live and retiring blocks after any
    /// measured frame; read only in the churn phases (0 otherwise).
    pub peak_held_bytes: u64,
}

impl PhaseReport {
    /// `Wgpu` allocations per measured frame.
    pub fn wgpu_allocs_per_frame(&self) -> f64 {
        self.wgpu_allocs as f64 / f64::from(self.frames.max(1))
    }

    /// The window's counters over the phase, from `before` to `after`, and
    /// the store's gauges at its end.
    fn take_counters(&mut self, before: &Counters, after: &Counters) {
        let (was, now) = (&before.upload, &after.upload);
        self.frames_staged = now.frames_staged - was.frames_staged;
        self.upload_waits = now.upload_waits - was.upload_waits;
        self.upload_wait_us = now.upload_wait_us - was.upload_wait_us;
        self.ring_waits = now.ring_waits - was.ring_waits;
        self.ring_wait_us = now.ring_wait_us - was.ring_wait_us;
        self.moves = after.store.moves - before.store.moves;
        self.live_bytes = after.store.live_bytes;
        self.high_water_bytes = after.store.high_water_bytes;
    }

    /// The report line.
    pub fn line(&self) -> String {
        let gpu = self
            .gpu_ms
            .map_or_else(|| "none".to_owned(), |gpu| gpu.to_string());
        let load = self
            .load
            .map_or_else(|| "unknown".to_owned(), |load| format!("{load:.2}"));
        let [structure, draw_list] = [self.structure_us, self.draw_list_us]
            .map(|spread| spread.map_or_else(|| "off".to_owned(), |spread| spread.to_string()));
        format!(
            "{} scene={} phase={} pacing={} route={} frames={} draws={} instances={} \
             written_bytes={} uploaded_bytes={} own_allocs={} wgpu_allocs_per_frame={:.2} \
             apply_us={} frame_cpu_us={} poll_us={} poll_allocs={} frames_staged={} \
             late_frames={} upload_waits={} upload_wait_us={} ring_waits={} ring_wait_us={} \
             gpu_ms={gpu} gpu_invalid={} \
             load={load} moves={} structure_us_per_change={structure} draw_list_us={draw_list} \
             live_bytes={} high_water_bytes={} peak_held_bytes={}",
            self.family,
            self.scene,
            self.phase.name(),
            self.pacing.name(),
            self.route,
            self.frames,
            self.draws,
            self.instances,
            self.written_bytes,
            self.uploaded_bytes,
            self.own_allocs,
            self.wgpu_allocs_per_frame(),
            self.apply_us,
            self.frame_cpu_us,
            self.poll_us,
            self.poll_allocs,
            self.frames_staged,
            self.late_frames,
            self.upload_waits,
            self.upload_wait_us,
            self.ring_waits,
            self.ring_wait_us,
            self.gpu_invalid,
            self.moves,
            self.live_bytes,
            self.high_water_bytes,
            self.peak_held_bytes,
        )
    }
}

/// One window drawing one grid scene.
pub struct SceneRun {
    window: WindowRenderer,
    target: RetainedTarget,
    grid: Box<dyn SceneGrid>,
    delta: FrameDelta,
    /// The FULL frame's bytes: what its delta and the renderer's derived
    /// streams (resolved rows, globals, the dash table) carried, and what
    /// was uploaded. The
    /// record and palette bytes come from the delta; the rows and globals
    /// from the renderer's own reports, so only the first two are checked
    /// independently.
    pub setup_bytes: (u64, u64),
}

impl SceneRun {
    /// A window on `shared` drawing the flat quad grid of `size`, after
    /// its FULL frame has completed. `gpu_timing_frames` 0 records no
    /// timestamps.
    pub fn new(shared: &Arc<DeviceShared>, size: GridSize, gpu_timing_frames: u32) -> Self {
        Self::with_grid(shared, Box::new(QuadGrid::new(size)), gpu_timing_frames)
    }

    /// As [`Self::new`], drawing `grid` (a mixed quad grid or the line
    /// grid, for instance).
    pub fn with_grid(
        shared: &Arc<DeviceShared>,
        grid: Box<dyn SceneGrid>,
        gpu_timing_frames: u32,
    ) -> Self {
        let config = WindowConfig {
            gpu_timing_frames,
            ..grid.config()
        };
        let mut window = WindowRenderer::new(shared, config);
        let target = RetainedTarget::new(shared, quads::TARGET.0, quads::TARGET.1);
        let full = grid.full();
        let palette: u64 = full
            .palette_writes()
            .iter()
            .map(|w| u64::from(w.count) * 16)
            .sum();
        let applied = window.apply(&full);
        let frame = window.render_full(&target);
        let derived = applied.row_bytes + frame.globals_bytes + frame.dash_bytes;
        let written = quads::run_bytes(&full) + palette + derived;
        let mut run = Self {
            window,
            target,
            grid,
            delta: FrameDelta::new(),
            setup_bytes: (written, 0),
        };
        run.setup_bytes.1 = run.uploaded();
        run.wait();
        run
    }

    /// The window.
    pub const fn window(&self) -> &WindowRenderer {
        &self.window
    }

    fn uploaded(&self) -> u64 {
        let upload = self.window.counters().upload;
        upload.bytes_in_place + upload.bytes_staged + upload.bytes_queue_written
    }

    /// Spin on zero-timeout checks until the window's last frame is done.
    pub fn wait(&mut self) {
        while !self.window.poll_completion() {
            std::thread::yield_now();
        }
    }

    /// One frame of `phase`, timed: the completion check, then apply, then
    /// encode and submit. Returns the frame's region counts, its draws and
    /// instances, and the three times.
    pub fn frame(&mut self, phase: Phase) -> Frame {
        self.grid.next(phase, &mut self.delta);
        let a0 = AllocSnapshot::now();
        let t0 = Instant::now();
        self.window.begin_frame();
        let t1 = Instant::now();
        let a1 = AllocSnapshot::now();
        let applied = self.window.apply(&self.delta);
        let t2 = Instant::now();
        let report = self.window.render_full(&self.target);
        let t3 = Instant::now();
        let draw_list_us = report.draw_list_ns as f64 / 1e3;
        let a2 = AllocSnapshot::now();
        Frame {
            allocs: a2.since(a0),
            poll_allocs: a1.since(a0).allocs(),
            draws: report.draws,
            instances: report.instances,
            written: quads::run_bytes(&self.delta),
            poll: t1 - t0,
            apply: t2 - t1,
            cpu: t3 - t0,
            structure_us: applied.structure_ns as f64
                / 1e3
                / f64::from(applied.changed_segments.max(1)),
            draw_list_us,
        }
    }

    /// Run [`WARMUP`] and then `frames` frames of `phase` with `pacing`.
    pub fn phase(&mut self, phase: Phase, pacing: Pacing, frames: u32) -> PhaseReport {
        let mut gpu = Vec::new();
        self.window.read_gpu_times(&mut gpu);
        gpu.clear();
        let mut times: [Vec<f64>; 5] = Default::default();
        for list in &mut times {
            list.reserve(frames as usize);
        }
        let mut report = PhaseReport {
            family: self.grid.family(),
            scene: self.grid.size_name(),
            phase,
            pacing,
            route: self.window.route().name(),
            frames,
            draws: 0,
            instances: 0,
            written_bytes: 0,
            uploaded_bytes: 0,
            own_allocs: 0,
            wgpu_allocs: 0,
            apply_us: Spread::default(),
            frame_cpu_us: Spread::default(),
            poll_us: Spread::default(),
            poll_allocs: 0,
            frames_staged: 0,
            late_frames: 0,
            upload_waits: 0,
            upload_wait_us: 0,
            ring_waits: 0,
            ring_wait_us: 0,
            gpu_ms: None,
            gpu_invalid: 0,
            load: None,
            moves: 0,
            structure_us: None,
            draw_list_us: None,
            live_bytes: 0,
            high_water_bytes: 0,
            peak_held_bytes: 0,
        };
        let mut before = self.window.counters();
        let mut uploaded = 0;
        let mut slot = Instant::now();
        for i in 0..WARMUP + frames {
            if i == WARMUP {
                before = self.window.counters();
                uploaded = self.uploaded();
            }
            match pacing {
                Pacing::Paced => {
                    let now = Instant::now();
                    if slot > now {
                        std::thread::sleep(slot - now);
                    }
                }
                Pacing::PacedSpin => {
                    while Instant::now() < slot {
                        std::hint::spin_loop();
                    }
                }
                Pacing::Fenced => self.wait(),
                Pacing::BackToBack => {}
            }
            let frame = self.frame(phase);
            if matches!(pacing, Pacing::Paced | Pacing::PacedSpin) {
                slot += PERIOD;
                let now = Instant::now();
                if now > slot {
                    // Missed the next slot: take the first one still ahead.
                    report.late_frames += u64::from(i >= WARMUP);
                    while slot <= now {
                        slot += PERIOD;
                    }
                }
            }
            if i < WARMUP {
                continue;
            }
            if matches!(phase, Phase::Churn | Phase::ChurnMixed) {
                // Outside the frame's timing and allocation counts.
                let store = self.window.counters().store;
                report.peak_held_bytes = report
                    .peak_held_bytes
                    .max(store.live_bytes + store.retiring_bytes);
            }
            report.own_allocs += frame.allocs.region(AllocRegion::Own).allocs;
            report.wgpu_allocs += frame.allocs.region(AllocRegion::Wgpu).allocs;
            report.poll_allocs += frame.poll_allocs;
            report.written_bytes += frame.written;
            report.draws = frame.draws;
            report.instances = frame.instances;
            times[0].push(micros(frame.apply));
            times[1].push(micros(frame.cpu));
            times[2].push(micros(frame.poll));
            if cfg!(feature = "metrics") {
                if phase != Phase::Static {
                    times[3].push(frame.structure_us);
                }
                times[4].push(frame.draw_list_us);
            }
        }
        let after = self.window.counters();
        report.uploaded_bytes = self.uploaded() - uploaded;
        report.take_counters(&before, &after);
        let [apply, cpu, poll, structure, draw_list] = &mut times;
        report.structure_us = Spread::of(structure);
        report.draw_list_us = Spread::of(draw_list);
        report.apply_us = Spread::of(apply).unwrap_or_default();
        report.frame_cpu_us = Spread::of(cpu).unwrap_or_default();
        report.poll_us = Spread::of(poll).unwrap_or_default();
        self.window.read_gpu_times(&mut gpu);
        report.gpu_invalid = self.window.counters().invalid_gpu_times - after.invalid_gpu_times;
        let measured = gpu.len().saturating_sub(frames as usize);
        report.gpu_ms = Spread::of(&mut gpu[measured..]);
        report.load = load_average();
        self.wait();
        report
    }
}

/// One timed frame.
#[derive(Debug, Clone, Copy)]
pub struct Frame {
    /// Allocations by region, the completion check included.
    pub allocs: AllocSnapshot,
    /// Allocations in any region during the completion check.
    pub poll_allocs: u64,
    /// Draw calls.
    pub draws: u32,
    /// Instances drawn.
    pub instances: u32,
    /// Record bytes the frame's delta carried.
    pub written: u64,
    /// The completion check.
    pub poll: Duration,
    /// `apply`.
    pub apply: Duration,
    /// The check, apply, encode and submit.
    pub cpu: Duration,
    /// The store's structural passes per changed segment, in µs (0 without
    /// the `metrics` feature or a change).
    pub structure_us: f64,
    /// Building the draw list, in µs (0 without the `metrics` feature).
    pub draw_list_us: f64,
}

fn micros(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e6
}

/// The one-minute load average, from `sysctl` on macOS.
fn load_average() -> Option<f64> {
    let output = std::process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    text.split_whitespace().find_map(|word| word.parse().ok())
}

/// The binary's `acceptance` subcommand; returns its exit code, 2 without
/// an adapter.
///
/// It runs every scene and phase paced (sleeping, then spinning) and back
/// to back, one line each on stdout. `--frames=N` sets the measured frames
/// per phase (default 480).
pub fn main(args: impl Iterator<Item = String>) -> i32 {
    let mut frames = 480;
    for arg in args {
        if let Some(value) = arg.strip_prefix("--frames=") {
            frames = value.parse().unwrap_or(frames);
        }
    }
    let shared = match DeviceShared::new(&DeviceOptions::from_env()) {
        Ok(shared) => shared,
        Err(error) => {
            eprintln!("==== {error} ====");
            eprintln!("kui-render-bench wrote no rows");
            return 2;
        }
    };
    let info = shared.adapter_info();
    println!(
        "# kui-render-bench quads: adapter={:?} backend={:?} route={} timestamps={} \
         format={:?} metrics={}",
        info.name,
        info.backend,
        shared.route().name(),
        shared.timestamp_period().is_some(),
        RetainedTarget::FORMAT,
        cfg!(feature = "metrics")
    );
    let grids: [MakeGrid; 4] = [
        || Box::new(QuadGrid::new(GridSize::K1)),
        || Box::new(QuadGrid::new(GridSize::K145)),
        || Box::new(QuadGrid::with_style(GridSize::K145, QuadStyle::Rounded)),
        || Box::new(LineGrid::new()),
    ];
    for grid in grids {
        let mut run = SceneRun::with_grid(&shared, grid(), GPU_TIMING_FRAMES);
        let (written, uploaded) = run.setup_bytes;
        println!(
            "{} scene={} phase=full written_bytes={written} uploaded_bytes={uploaded}",
            run.grid.family(),
            run.grid.size_name()
        );
        for &phase in run.grid.phases() {
            for pacing in [Pacing::Paced, Pacing::PacedSpin, Pacing::BackToBack] {
                println!("{}", run.phase(phase, pacing, frames).line());
            }
        }
    }
    0
}

/// The binary's `churn` subcommand; returns its exit code, 2 without an
/// adapter or for a grid it cannot run.
///
/// It runs one grid's churn phase paced and spinning for `--seconds=N`
/// (default 300), one sample line every `--every=N` seconds (default 10),
/// then a summary line. `--size=1k` or `--size=145k` (the default) picks
/// the grid for the churn phase, where picked segments toggle between one
/// quad and two. `--sizes=mixed` runs the churn_mixed phase instead, on
/// the 1k grid only: segments of 1 to 130 quads, picked ones taking a new
/// count; its rows and summary are labelled `churn_mixed`. Build with
/// `--features metrics` for the per-change structure times.
///
/// Its rows are the store's quiet-machine checks: the structural CPU per
/// changed segment (p50 at most 0.5 µs), resident memory flat within ±5 %
/// after the first sample, and the slabs' high-water mark against the
/// most bytes held in live and retiring blocks (more than 2x on the mixed
/// sizes means compaction off the frame path).
pub fn churn_main(args: impl Iterator<Item = String>) -> i32 {
    let (mut size, mut mixed, mut seconds, mut every) = (None, false, 300u64, 10u64);
    for arg in args {
        if let Some(value) = arg.strip_prefix("--seconds=") {
            seconds = value.parse().unwrap_or(seconds);
        } else if let Some(value) = arg.strip_prefix("--every=") {
            every = value.parse().unwrap_or(every).max(1);
        } else if arg == "--size=1k" {
            size = Some(GridSize::K1);
        } else if arg == "--size=145k" {
            size = Some(GridSize::K145);
        } else if arg == "--sizes=mixed" {
            mixed = true;
        }
    }
    let (phase, size) = if mixed {
        if size == Some(GridSize::K145) {
            eprintln!("==== mixed sizes run on the 1k grid only ====");
            return 2;
        }
        (Phase::ChurnMixed, GridSize::K1)
    } else {
        (Phase::Churn, size.unwrap_or(GridSize::K145))
    };
    let shared = match DeviceShared::new(&DeviceOptions::from_env()) {
        Ok(shared) => shared,
        Err(error) => {
            eprintln!("==== {error} ====");
            return 2;
        }
    };
    let label = phase.name();
    println!(
        "# kui-render-bench {label}: scene={} seconds={seconds} format={:?} metrics={} load={:?}",
        size.name(),
        RetainedTarget::FORMAT,
        cfg!(feature = "metrics"),
        load_average()
    );
    let grid = if mixed {
        QuadGrid::mixed(size)
    } else {
        QuadGrid::new(size)
    };
    let mut run = SceneRun::with_grid(&shared, Box::new(grid), 0);
    let frames = u32::try_from(every * 120).unwrap_or(u32::MAX);
    let (mut rss, mut structure, mut draw_list, mut peak, mut last) =
        (Vec::new(), Vec::new(), Vec::new(), 0, None);
    for sample in 0..seconds.div_ceil(every) {
        let report = run.phase(phase, Pacing::PacedSpin, frames);
        let kb = resident_kb();
        rss.extend(kb);
        structure.extend(report.structure_us.map(|spread| spread.p50));
        draw_list.extend(report.draw_list_us.map(|spread| spread.p50));
        peak = peak.max(report.peak_held_bytes);
        println!("{label} sample={sample} rss_kb={kb:?} {}", report.line());
        last = Some(report);
    }
    let Some(last) = last else { return 0 };
    // Flat after the first sample, which still holds the window's set-up.
    let settled = rss.get(1..).unwrap_or_default();
    let (low, high) = settled.iter().fold((u64::MAX, 0), |(low, high), &kb| {
        (low.min(kb), high.max(kb))
    });
    let spread = high.saturating_sub(low) as f64 / low.max(1) as f64 * 100.0;
    let ratio = last.high_water_bytes as f64 / last.live_bytes.max(1) as f64;
    let over_peak = last.high_water_bytes as f64 / peak.max(1) as f64;
    let store = run.window().counters().store;
    println!(
        "{label} summary scene={} rss_spread_pct={spread:.2} rss_kb={low}..{high} \
         high_water_over_live={ratio:.2} high_water_over_peak_held={over_peak:.2} \
         high_water_bytes={} peak_held_bytes={peak} over_budget={} not_drawn={} \
         structure_us_per_change_p50={:?} draw_list_us_p50={:?} draws={}",
        size.name(),
        last.high_water_bytes,
        store.over_budget,
        store.not_drawn,
        Spread::of(&mut structure).map(|spread| spread.p50),
        Spread::of(&mut draw_list).map(|spread| spread.p50),
        last.draws
    );
    0
}

/// This process's resident set in KB, read with `ps` between samples.
fn resident_kb() -> Option<u64> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}
