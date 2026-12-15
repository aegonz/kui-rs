//! The renderer's acceptance run: each grid scene's phases, paced at
//! 120 Hz, back to back or fenced, with the numbers its plan asks for, one
//! line each.
//!
//! The run is headless: it draws into a retained texture and opens no
//! window. Without an adapter it prints the `NO GPU ADAPTER` banner, writes
//! no rows and exits 2.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_records::FrameDelta;
use kui_render::regions::AllocRegion;
use kui_render::{
    Counters, DeviceOptions, DeviceShared, FrameReport, RetainedTarget, WindowConfig,
    WindowRenderer,
};

use crate::counters::Snapshot as AllocSnapshot;
use crate::scenes::board::CellBoard;
use crate::scenes::glyphs::{EmojiLabels, FAMILY as GLYPHS, GlyphLabels, GlyphStyle, MixedLabels};
use crate::scenes::keys::{FAMILY as KEYS, KeyScene, KeyStep};
use crate::scenes::lines::{FAMILY as LINES, LineGrid};
use crate::scenes::list::{FAMILY as LIST, FLUSH_FAMILY, ListRows, ListScene, ListSize, ListStyle};
use crate::scenes::quads::{self, GridSize, Phase, QuadGrid, QuadStyle};
use crate::scenes::{MakeGrid, SceneGrid};

/// The frame period at 120 Hz.
pub const PERIOD: Duration = Duration::from_nanos(8_333_333);

/// The sleep between [`SceneRun::wait`]'s completion checks: kui-render's
/// own wait between zero-timeout polls (`DeviceShared::wait`, 50 µs).
pub const WAIT_STEP: Duration = Duration::from_micros(50);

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
    /// Of `draws`, those by the colour glyph pipeline (glyph runs not
    /// flagged `Run::SLIM`, and slim ones drawn with them), in the last
    /// frame.
    pub color_draws: u32,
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
    /// The store's painter-order sorts over the phase.
    pub sorts: u64,
    /// The store's painter-list walks over the phase: a segment added,
    /// removed or moved in order, or a run-table compaction. A segment
    /// whose run count changed is spliced instead (`splices`), and so is
    /// one whose kept run moved to another row (a press): a window of its
    /// own length, which moves no other entry.
    pub rebuilds: u64,
    /// The segments whose painter entries the store spliced in place of a
    /// walk over the phase (F-771); 0 without the `metrics` feature.
    pub splices: u64,
    /// The store's structural passes per changed segment, in µs; only with
    /// the `metrics` feature.
    pub structure_us: Option<Spread>,
    /// Building the draw list per frame (the re-sort and the walk of every
    /// live segment after a structural change), in µs; only with the
    /// `metrics` feature.
    pub draw_list_us: Option<Spread>,
    /// The whole encode per frame (the draw lists and layers, the order
    /// ring's write and the passes' recording; not the submit), in µs;
    /// only with the `metrics` feature.
    pub encode_us: Option<Spread>,
    /// The renderer's `render` or `render_full` call per frame, in µs: the
    /// CPU a frame spends drawing, without the scene's delta, the apply
    /// and the completion check.
    pub render_us: Spread,
    /// The submit per frame (frames that submitted), in µs; only with the
    /// `metrics` feature.
    pub submit_us: Option<Spread>,
    /// The frames were drawn by the per-run reference renderer.
    pub reference: bool,
    /// Slots of the order ring drawn in the last frame: instances, spare
    /// slots included.
    pub ordered_instances: u32,
    /// Frames that built their draw lists again.
    pub lists_built: u64,
    /// Frames that patched their draw lists in place.
    pub lists_patched: u64,
    /// Of `lists_built`, frames drawn whole whose build only frames drawn
    /// in damaged rects before them asked for (F-771); 0 without the
    /// `metrics` feature.
    pub lists_built_deferred: u64,
    /// Of the frames that built their lists, those whose entries' addresses
    /// alone changed (the lists had no room for them).
    pub order_relayouts: u64,
    /// Patched frames whose list went whole to a free region: the GPU read
    /// its region, and the rewritten ranges were too many to stage.
    pub order_patch_fallbacks: u64,
    /// Order-ring growths (transition frames that wait for the GPU).
    pub ring_grows: u64,
    /// Bytes written to the order ring.
    pub order_bytes: u64,
    /// Frames whose order-ring bytes, as the uploader counted them, were
    /// not 4 a slot (at least 16) when they built their lists, not the
    /// rewritten slots' (or the whole list's) when they patched them, or
    /// not 0 when they did neither.
    pub order_mismatches: u64,
    /// Footprints and layer offsets computed.
    pub footprint_writes: u64,
    pub layer_writes: u64,
    /// Layering entries visited: what a frame's layering cost follows.
    pub entries_walked: u64,
    /// The most layer offsets any measured frame computed (F-764 A1's
    /// tail, read in work).
    pub max_layer_writes: u32,
    /// The layering's fallbacks to layering whole
    /// ([`FrameReport::layer_fallbacks`]), the child groups' entries its
    /// cuts carried ([`FrameReport::entries_carried`]) and the groups they
    /// kept whole ([`FrameReport::groups_kept`]), over the measured frames.
    pub layer_fallbacks: u64,
    pub entries_carried: u64,
    pub groups_kept: u64,
    /// The structural frames that patched the last cut in their windows
    /// instead of cutting again ([`FrameReport::cut_patched`]), and the
    /// groups those patches moved ([`FrameReport::groups_moved`]), over
    /// the measured frames (F-771 step 4a).
    pub cuts_patched: u64,
    pub groups_moved: u64,
    /// The structural frames that cut again instead, by reason, in
    /// [`kui_render::CutFallback::ALL`]'s order.
    pub cut_fallbacks: [u64; kui_render::CutFallback::ALL.len()],
    /// The store's live and high-water bytes after the phase.
    pub live_bytes: u64,
    pub high_water_bytes: u64,
    /// The most bytes the store held in live and retiring blocks after any
    /// measured frame; read only in the churn phases (0 otherwise).
    pub peak_held_bytes: u64,
    /// The frames were drawn with `render` (only what changed since the
    /// last picture), not `render_full`.
    pub damaged: bool,
    /// Of the measured frames drawn with `render`: those drawn in their
    /// damaged rects only, those that submitted nothing, those redrawn
    /// whole, and the pixels the damaged ones covered.
    pub partial_frames: u64,
    pub identical_frames: u64,
    pub full_frames: u64,
    pub damage_pixels: u64,
    /// Of the frames redrawn whole: those whose damage passed a
    /// reservation, and those whose rects covered more than half the
    /// target.
    pub overflow_frames: u64,
    pub large_frames: u64,
}

impl PhaseReport {
    /// [`Self::cut_fallbacks`] as `Reason:count` joined by `+`, or `none`.
    fn cut_fallbacks_text(&self) -> String {
        let text: Vec<String> = kui_render::CutFallback::ALL
            .iter()
            .zip(self.cut_fallbacks)
            .filter(|&(_, count)| count > 0)
            .map(|(why, count)| format!("{why:?}:{count}"))
            .collect();
        if text.is_empty() {
            "none".to_owned()
        } else {
            text.join("+")
        }
    }

    /// `Wgpu` allocations per measured frame.
    pub fn wgpu_allocs_per_frame(&self) -> f64 {
        self.wgpu_allocs as f64 / f64::from(self.frames.max(1))
    }

    /// Add a measured frame's renderer report; `ring_bytes` is what the
    /// uploader took for the order ring that frame.
    fn take_drawn(&mut self, drawn: &FrameReport, ring_bytes: u64) {
        self.ordered_instances = drawn.ordered_instances;
        self.lists_built += u64::from(drawn.lists_built);
        self.lists_patched += u64::from(drawn.lists_patched);
        self.lists_built_deferred += u64::from(drawn.lists_built_deferred);
        self.order_bytes += drawn.order_bytes;
        self.order_mismatches += u64::from(ring_bytes != order_bytes(drawn) + drawn.damage_bytes);
        self.damage_pixels += drawn.damage_pixels;
        self.footprint_writes += u64::from(drawn.footprint_writes);
        self.layer_writes += u64::from(drawn.layer_writes);
        self.entries_walked += u64::from(drawn.entries_walked);
        self.max_layer_writes = self.max_layer_writes.max(drawn.layer_writes);
        self.layer_fallbacks += u64::from(drawn.layer_fallbacks);
        self.entries_carried += u64::from(drawn.entries_carried);
        self.groups_kept += u64::from(drawn.groups_kept);
        self.cuts_patched += u64::from(drawn.cut_patched);
        self.groups_moved += u64::from(drawn.groups_moved);
        if let Some(why) = drawn.cut_fallback {
            let at = kui_render::CutFallback::ALL
                .iter()
                .position(|&reason| reason == why)
                .expect("every reason is listed");
            self.cut_fallbacks[at] += 1;
        }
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
        self.sorts = after.store.sorts - before.store.sorts;
        self.rebuilds = after.store.rebuilds - before.store.rebuilds;
        self.splices = after.store.splices - before.store.splices;
        let (was, now) = (&before.encode, &after.encode);
        self.order_relayouts = now.order_relayouts - was.order_relayouts;
        self.order_patch_fallbacks = now.order_patch_fallbacks - was.order_patch_fallbacks;
        self.ring_grows = now.ring_grows - was.ring_grows;
        self.live_bytes = after.store.live_bytes;
        self.high_water_bytes = after.store.high_water_bytes;
        let (was, now) = (&before.damage, &after.damage);
        self.partial_frames = now.partial_frames - was.partial_frames;
        self.identical_frames = now.identical_frames - was.identical_frames;
        self.full_frames = now.full_frames - was.full_frames;
        self.overflow_frames = now.overflows - was.overflows;
        self.large_frames = now.large - was.large;
    }

    /// The report line.
    pub fn line(&self) -> String {
        let gpu = self
            .gpu_ms
            .map_or_else(|| "none".to_owned(), |gpu| gpu.to_string());
        let load = self
            .load
            .map_or_else(|| "unknown".to_owned(), |load| format!("{load:.2}"));
        let [structure, draw_list, encode, submit] = [
            self.structure_us,
            self.draw_list_us,
            self.encode_us,
            self.submit_us,
        ]
        .map(|spread| spread.map_or_else(|| "off".to_owned(), |spread| spread.to_string()));
        format!(
            "{} scene={} phase={} pacing={} encode={} route={} frames={} draws={} instances={} \
             written_bytes={} uploaded_bytes={} own_allocs={} wgpu_allocs_per_frame={:.2} \
             apply_us={} frame_cpu_us={} poll_us={} poll_allocs={} frames_staged={} \
             late_frames={} upload_waits={} upload_wait_us={} ring_waits={} ring_wait_us={} \
             gpu_ms={gpu} gpu_invalid={} \
             load={load} moves={} sorts={} rebuilds={} splices={} structure_us_per_change={structure} \
             draw_list_us={draw_list} \
             encode_us={encode} render_us={} submit_us={submit} ordered_instances={} \
             lists_built={} lists_patched={} lists_built_deferred={} \
             order_relayouts={} order_patch_fallbacks={} ring_grows={} order_bytes={} \
             order_mismatches={} footprint_writes={} layer_writes={} entries_walked={} \
             max_layer_writes={} layer_fallbacks={} entries_carried={} groups_kept={} live_bytes={} high_water_bytes={} peak_held_bytes={} render={} partial_frames={} \
             identical_frames={} full_frames={} overflow_frames={} large_frames={} \
             damage_px_per_partial={} color_draws={} cuts_patched={} groups_moved={} \
             cut_fallbacks={}",
            self.family,
            self.scene,
            self.phase.name(),
            self.pacing.name(),
            if self.reference { "per_run" } else { "layered" },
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
            self.sorts,
            self.rebuilds,
            self.splices,
            self.render_us,
            self.ordered_instances,
            self.lists_built,
            self.lists_patched,
            self.lists_built_deferred,
            self.order_relayouts,
            self.order_patch_fallbacks,
            self.ring_grows,
            self.order_bytes,
            self.order_mismatches,
            self.footprint_writes,
            self.layer_writes,
            self.entries_walked,
            self.max_layer_writes,
            self.layer_fallbacks,
            self.entries_carried,
            self.groups_kept,
            self.live_bytes,
            self.high_water_bytes,
            self.peak_held_bytes,
            if self.damaged { "damaged" } else { "full" },
            self.partial_frames,
            self.identical_frames,
            self.full_frames,
            self.overflow_frames,
            self.large_frames,
            self.damage_pixels / self.partial_frames.max(1),
            self.color_draws,
            self.cuts_patched,
            self.groups_moved,
            self.cut_fallbacks_text(),
        )
    }
}

/// How a scene's frames are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drawn {
    /// With `render_full`: everything.
    Whole,
    /// With `render`: only what changed since the last picture.
    Damaged,
    /// With `render`, and every frame in its damaged rects: a workload that
    /// measures a frame drawn in rects checks, after its measured frames,
    /// that it still does ([`SceneRun::partial_frames`]).
    InRects,
    /// With `render`, and every frame identical (nothing submitted): a
    /// workload that measures a sub-pixel no-op checks, after its measured
    /// frames, that it still does ([`SceneRun::identical_frames`]).
    Identical,
    /// With `render_full`, each measured frame after unmeasured frames drawn
    /// with `render`: the first redraws whole (the measured frame before it
    /// kept no picture), the others in their damaged rects; the run checks
    /// those after the measured frames, and that each measured frame built
    /// the draw lists. The measured frame is the first drawn whole after
    /// frames drawn in rects (F-771's deferred build).
    WholeAfterRects,
}

/// One window drawing one grid scene.
pub struct SceneRun {
    window: WindowRenderer,
    target: RetainedTarget,
    grid: Box<dyn SceneGrid>,
    delta: FrameDelta,
    /// The window draws with the per-run reference renderer.
    reference: bool,
    /// Frames are drawn with `render`, else `render_full`.
    damaged: bool,
    /// The FULL frame's bytes: what its delta and the renderer's derived
    /// streams (resolved rows, the slot table, globals, the dash table, the
    /// order ring) carried, and what was uploaded. The record and palette bytes come
    /// from the delta; the derived streams from the renderer's own reports,
    /// so only the first two are checked independently.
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
        grid.prepare(shared);
        let full = grid.full();
        let palette: u64 = full
            .palette_writes()
            .iter()
            .map(|w| u64::from(w.count) * 16)
            .sum();
        let applied = window.apply(&full);
        let frame = window.render_full(&target);
        let derived = applied.row_bytes
            + applied.slot_bytes
            + frame.globals_bytes
            + frame.dash_bytes
            + frame.order_bytes;
        let written = quads::run_bytes(&full) + palette + derived;
        let mut run = Self {
            window,
            target,
            grid,
            delta: FrameDelta::new(),
            reference: false,
            damaged: false,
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

    /// The scene.
    pub fn grid(&self) -> &dyn SceneGrid {
        self.grid.as_ref()
    }

    /// Draw the next frames with the per-run reference renderer (one draw
    /// per run, in painter's order) or, with `false`, the layered order
    /// lists. A measurement only, so only with the `metrics` feature.
    #[cfg(feature = "metrics")]
    pub fn set_reference(&mut self, reference: bool) {
        self.reference = reference;
        self.window.set_encode_mode(if reference {
            kui_render::EncodeMode::PerRun
        } else {
            kui_render::EncodeMode::Layered
        });
    }

    /// Draw the next frames with `render`, only what changed since the
    /// last picture, or with `render_full` (`false`, the default).
    pub fn set_damaged(&mut self, damaged: bool) {
        self.damaged = damaged;
    }

    /// The frames `render` has drawn in their damaged rects only.
    pub fn partial_frames(&self) -> u64 {
        self.window.counters().damage.partial_frames
    }

    /// The frames `render` returned `IdenticalComposite` for (nothing submitted).
    pub fn identical_frames(&self) -> u64 {
        self.window.counters().damage.identical_frames
    }

    /// Keep at most `cap` damage rects a frame from the next frame on. A
    /// measurement only, so only with the `metrics` feature.
    #[cfg(feature = "metrics")]
    pub fn set_damage_rects(&mut self, cap: usize) {
        self.window.set_damage_rects(cap);
    }

    /// The retained target's pixels, once the last frame has completed;
    /// `shared` is the window's device.
    pub fn pixels(&mut self, shared: &DeviceShared) -> Vec<u8> {
        self.wait();
        self.target.read_pixels(shared)
    }

    fn uploaded(&self) -> u64 {
        let upload = self.window.counters().upload;
        upload.bytes_in_place + upload.bytes_staged + upload.bytes_queue_written
    }

    /// Zero-timeout checks until the window's last frame is done, with a
    /// sleep of [`WAIT_STEP`] between them, as `DeviceShared::wait` does: a
    /// spin would keep a core busy while the GPU finishes, beside the threads
    /// the off-thread measure reads.
    pub fn wait(&mut self) {
        while !self.window.poll_completion() {
            std::thread::sleep(WAIT_STEP);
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
        let report = if self.damaged {
            self.window.render(&self.target)
        } else {
            self.window.render_full(&self.target)
        };
        let t3 = Instant::now();
        let draw_list_us = report.draw_list_ns as f64 / 1e3;
        let a2 = AllocSnapshot::now();
        Frame {
            allocs: a2.since(a0),
            poll_allocs: a1.since(a0).allocs(),
            draws: report.draws,
            instances: report.instances,
            report,
            written: quads::run_bytes(&self.delta),
            others: applied.record_bytes
                + applied.transient_bytes
                + applied.row_bytes
                + applied.palette_bytes
                + applied.slot_bytes
                + report.globals_bytes
                + report.dash_bytes,
            poll: t1 - t0,
            apply: t2 - t1,
            render: t3 - t2,
            cpu: t3 - t0,
            structure_us: applied.structure_ns as f64
                / 1e3
                / f64::from(applied.changed_segments.max(1)),
            draw_list_us,
        }
    }

    /// A report for `frames` frames of `phase` with `pacing`, with nothing
    /// counted yet.
    fn empty_report(&self, phase: Phase, pacing: Pacing, frames: u32) -> PhaseReport {
        PhaseReport {
            family: self.grid.family(),
            scene: self.grid.size_name(),
            phase,
            pacing,
            route: self.window.route().name(),
            frames,
            draws: 0,
            color_draws: 0,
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
            sorts: 0,
            rebuilds: 0,
            splices: 0,
            structure_us: None,
            draw_list_us: None,
            encode_us: None,
            render_us: Spread::default(),
            submit_us: None,
            reference: self.reference,
            ordered_instances: 0,
            lists_built: 0,
            lists_patched: 0,
            lists_built_deferred: 0,
            order_relayouts: 0,
            order_patch_fallbacks: 0,
            ring_grows: 0,
            order_bytes: 0,
            order_mismatches: 0,
            footprint_writes: 0,
            layer_writes: 0,
            entries_walked: 0,
            max_layer_writes: 0,
            layer_fallbacks: 0,
            entries_carried: 0,
            groups_kept: 0,
            cuts_patched: 0,
            groups_moved: 0,
            cut_fallbacks: [0; kui_render::CutFallback::ALL.len()],
            live_bytes: 0,
            high_water_bytes: 0,
            peak_held_bytes: 0,
            damaged: self.damaged,
            partial_frames: 0,
            identical_frames: 0,
            full_frames: 0,
            damage_pixels: 0,
            overflow_frames: 0,
            large_frames: 0,
        }
    }

    /// Run [`WARMUP`] and then `frames` frames of `phase` with `pacing`.
    pub fn phase(&mut self, phase: Phase, pacing: Pacing, frames: u32) -> PhaseReport {
        let mut gpu = Vec::new();
        self.window.read_gpu_times(&mut gpu);
        gpu.clear();
        let mut times: [Vec<f64>; 8] = Default::default();
        for list in &mut times {
            list.reserve(frames as usize);
        }
        let mut report = self.empty_report(phase, pacing, frames);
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
            let ahead = self.uploaded();
            let frame = self.frame(phase);
            // What the uploader took past the delta's writes and the
            // frame's own globals and dash table: the order ring's bytes.
            let ring_bytes = (self.uploaded() - ahead).saturating_sub(frame.others);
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
            report.color_draws = frame.report.color_draws;
            report.instances = frame.instances;
            let drawn = frame.report;
            report.take_drawn(&drawn, ring_bytes);
            times[0].push(micros(frame.apply));
            times[1].push(micros(frame.cpu));
            times[2].push(micros(frame.poll));
            if cfg!(feature = "metrics") {
                if phase != Phase::Static {
                    times[3].push(frame.structure_us);
                }
                times[4].push(frame.draw_list_us);
                times[5].push(drawn.encode_ns as f64 / 1e3);
                if drawn.frame > 0 {
                    times[7].push(drawn.submit_ns as f64 / 1e3);
                }
            }
            times[6].push(micros(frame.render));
        }
        let after = self.window.counters();
        report.uploaded_bytes = self.uploaded() - uploaded;
        report.take_counters(&before, &after);
        let [
            apply,
            cpu,
            poll,
            structure,
            draw_list,
            encode,
            render,
            submit,
        ] = &mut times;
        report.structure_us = Spread::of(structure);
        report.draw_list_us = Spread::of(draw_list);
        report.encode_us = Spread::of(encode);
        report.render_us = Spread::of(render).unwrap_or_default();
        report.submit_us = Spread::of(submit);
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
    /// The renderer's report of the frame.
    pub report: FrameReport,
    /// Record bytes the frame's delta carried.
    pub written: u64,
    /// Bytes the uploader took for the apply's writes and the frame's
    /// globals and dash table: the rest of its tally for the frame is the
    /// order ring's (read around the frame by [`SceneRun::phase`], so the
    /// frame itself reads no counters).
    pub others: u64,
    /// The completion check.
    pub poll: Duration,
    /// `apply`.
    pub apply: Duration,
    /// `render` or `render_full`.
    pub render: Duration,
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

/// The order-ring bytes a frame writes.
///
/// 4 a slot (at least 16) when it built its lists and draws through the
/// ring; when it patched them, the bytes its report names (the rewritten
/// slots, or the whole list when it went to a free region); else none.
pub fn order_bytes(report: &FrameReport) -> u64 {
    if report.lists_patched {
        report.order_bytes
    } else if report.lists_built && report.ordered_instances > 0 {
        4 * u64::from(report.ordered_instances.max(4))
    } else {
        0
    }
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
/// an adapter, 1 for a `--family` no scene has (before it opens a device).
///
/// It runs every scene and phase paced (sleeping, then spinning) and back
/// to back, one line each on stdout. `--frames=N` sets the measured frames
/// per phase (default 480); `--family=NAME` runs only that family's scenes
/// (`quads`, `rrect`, `lines`, `glyphs`, `ui/list`, `ui/list_flush` or
/// `keys`), or `damage` runs the damage family alone (`damage_main`). With the
/// `metrics` feature the list scenes also run each phase paced (sleeping,
/// then spinning) with the per-run reference renderer, and a summary
/// follows (`list_summary`). The flush rows and their reference
/// (`ui/list_flush`, 2,000 rows at scale 2 and at 1) run spinning only, and
/// their summary follows (`flush_summary`). The glyph labels, their
/// quad equivalents and the mixed labels (quad and glyph in turn) run
/// spinning only, and the labels' summary follows (`glyph_summary`). The
/// key boards (F-580) run spinning only, drawn with `render` (what
/// changed).
pub fn main(args: impl Iterator<Item = String>) -> i32 {
    let (mut frames, mut family) = (480, None);
    for arg in args {
        if let Some(value) = arg.strip_prefix("--frames=") {
            frames = value.parse().unwrap_or(frames);
        } else if let Some(value) = arg.strip_prefix("--family=") {
            family = Some(value.to_owned());
        }
    }
    if let Some(name) = family.as_deref()
        && !known_family(name)
    {
        eprintln!("kui-render-bench acceptance: no scene is of family {name:?}");
        return 1;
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
        "# kui-render-bench quads: adapter={:?} backend={:?} device_type={:?} route={} \
         timestamps={} format={:?} metrics={}",
        info.name,
        info.backend,
        info.device_type,
        shared.route().name(),
        shared.timestamp_period().is_some(),
        RetainedTarget::FORMAT,
        cfg!(feature = "metrics")
    );
    if family.as_deref() == Some(DAMAGE) {
        damage_main(&shared, frames);
        return 0;
    }
    let grids = scenes();
    let (mut lists, mut flush, mut glyphs) = (Vec::new(), Vec::new(), Vec::new());
    for (name, grid) in grids {
        if family.as_deref().is_some_and(|family| family != name) {
            continue;
        }
        let grid = grid();
        assert_eq!(grid.family(), name, "a scene listed under its own family");
        let list = grid.family() == LIST;
        let flushed = grid.family() == FLUSH_FAMILY;
        let glyph = grid.family() == GLYPHS;
        let keys = grid.family() == KEYS;
        let mut run = SceneRun::with_grid(&shared, grid, GPU_TIMING_FRAMES);
        // The keys draw what changed, as a window does (F-580).
        run.set_damaged(keys);
        let (written, uploaded) = run.setup_bytes;
        println!(
            "{} scene={} phase=full written_bytes={written} uploaded_bytes={uploaded}",
            run.grid.family(),
            run.grid.size_name()
        );
        let pacings: &[Pacing] = if flushed || glyph || keys {
            &[Pacing::PacedSpin]
        } else {
            &[Pacing::Paced, Pacing::PacedSpin, Pacing::BackToBack]
        };
        for &phase in run.grid.phases() {
            for &pacing in pacings {
                let report = run.phase(phase, pacing, frames);
                println!("{}", report.line());
                if list && pacing != Pacing::BackToBack {
                    lists.push(report);
                } else if flushed {
                    flush.push(report);
                } else if glyph {
                    glyphs.push(report);
                }
            }
        }
        // Not at 20,000 rows: 60,000 draws a frame, and the summary reads
        // the reference at 2,000 (`list_layered_equals_per_run` checks the
        // pixels at 20,000).
        #[cfg(feature = "metrics")]
        if list && run.grid.size_name() != ListSize::Rows20k.name() {
            run.set_reference(true);
            for &phase in run.grid.phases() {
                for pacing in [Pacing::Paced, Pacing::PacedSpin] {
                    let report = run.phase(phase, pacing, frames);
                    println!("{}", report.line());
                    lists.push(report);
                }
            }
            run.set_reference(false);
        }
    }
    list_summary(&lists);
    flush_summary(&flush);
    glyph_summary(&glyphs);
    0
}

/// Whether `--family=NAME` names a family [`main`] runs: `damage`, or a
/// family of [`scenes`].
fn known_family(name: &str) -> bool {
    name == DAMAGE || scenes().iter().any(|&(listed, _)| listed == name)
}

/// Each scene beside its family, so a filtered run builds only the scenes
/// it measures (the key boards take a while to build). Each name is its
/// scene's own `family()` (the test
/// `each_listed_scene_is_of_its_listed_family`).
fn scenes() -> [(&'static str, MakeGrid); 23] {
    let scenes: [(&'static str, MakeGrid); 23] = [
        (QuadStyle::Flat.name(), || {
            Box::new(QuadGrid::new(GridSize::K1))
        }),
        (QuadStyle::Flat.name(), || {
            Box::new(QuadGrid::new(GridSize::K145))
        }),
        (QuadStyle::Rounded.name(), || {
            Box::new(QuadGrid::with_style(GridSize::K145, QuadStyle::Rounded))
        }),
        (LINES, || Box::new(LineGrid::new())),
        (GLYPHS, || Box::new(GlyphLabels::new(GlyphStyle::Glyphs))),
        (GLYPHS, || {
            Box::new(GlyphLabels::new(GlyphStyle::TurnedGlyphs))
        }),
        (GLYPHS, || Box::new(GlyphLabels::new(GlyphStyle::Quads))),
        (GLYPHS, || {
            Box::new(GlyphLabels::new(GlyphStyle::TurnedQuads))
        }),
        (GLYPHS, || Box::new(MixedLabels::new())),
        (GLYPHS, || Box::new(EmojiLabels::new())),
        (LIST, || Box::new(ListScene::new(ListSize::Rows2k))),
        (LIST, || Box::new(ListScene::new(ListSize::Rows200))),
        (LIST, || Box::new(ListScene::new(ListSize::Rows20k))),
        (FLUSH_FAMILY, || {
            Box::new(ListScene::with_style(ListSize::Rows2k, ListStyle::FLUSH[0]))
        }),
        (FLUSH_FAMILY, || {
            Box::new(ListScene::with_style(ListSize::Rows2k, ListStyle::FLUSH[1]))
        }),
        (FLUSH_FAMILY, || {
            Box::new(ListScene::with_style(ListSize::Rows2k, ListStyle::FLUSH[2]))
        }),
        (FLUSH_FAMILY, || {
            Box::new(ListScene::with_style(ListSize::Rows2k, ListStyle::FLUSH[3]))
        }),
        (KEYS, || Box::new(KeyScene::new(KeyStep::Hover, 1_000))),
        (KEYS, || Box::new(KeyScene::new(KeyStep::Hover, 10_000))),
        (KEYS, || Box::new(KeyScene::new(KeyStep::Press, 1_000))),
        (KEYS, || Box::new(KeyScene::new(KeyStep::Press, 10_000))),
        (KEYS, || Box::new(KeyScene::new(KeyStep::HoverPlain, 1_000))),
        (KEYS, || {
            Box::new(KeyScene::new(KeyStep::HoverPlain, 10_000))
        }),
    ];
    scenes
}

/// The glyph scenes' summary: per phase, the GPU p50 of the labels drawn
/// as glyphs and as their quads, on the root row (the normal path) and on
/// the turned row (the transformed path), each glyph row's over its quads'
/// (`gpu_ratio`), the mixed labels' GPU p50, and the render call's CPU p50
/// of the two glyph rows.
fn glyph_summary(reports: &[PhaseReport]) {
    let find = |style: GlyphStyle, phase: Phase| {
        reports
            .iter()
            .find(|report| report.scene == style.size_name() && report.phase == phase)
    };
    let gpu = |report: &PhaseReport| report.gpu_ms.map(|spread| spread.p50);
    let text = |value: Option<f64>| value.map_or_else(|| "none".to_owned(), |v| format!("{v:.3}"));
    let ratio = |glyphs: Option<f64>, quads: Option<f64>| match (glyphs, quads) {
        (Some(glyphs), Some(quads)) if quads > 0.0 => format!("{:.2}", glyphs / quads),
        _ => "none".to_owned(),
    };
    for phase in [Phase::Static, Phase::Tick] {
        let rows = GlyphStyle::ALL.map(|style| find(style, phase));
        let [Some(normal), Some(turned), Some(quads), Some(turned_quads)] = rows else {
            continue;
        };
        let (normal_gpu, turned_gpu) = (gpu(normal), gpu(turned));
        let (quads_gpu, turned_quads_gpu) = (gpu(quads), gpu(turned_quads));
        let other = |scene: &str| {
            reports
                .iter()
                .find(|report| report.scene == scene && report.phase == phase)
                .and_then(gpu)
        };
        let (mixed_gpu, emoji_gpu) = (other(MixedLabels::SIZE_NAME), other(EmojiLabels::SIZE_NAME));
        println!(
            "{GLYPHS} summary phase={} glyphs_gpu_ms={} quads_gpu_ms={} gpu_ratio={} \
             turned_gpu_ms={} turned_quads_gpu_ms={} turned_gpu_ratio={} mixed_gpu_ms={} \
             emoji_gpu_ms={} glyphs_render_us_p50={:.1} turned_render_us_p50={:.1}",
            phase.name(),
            text(normal_gpu),
            text(quads_gpu),
            ratio(normal_gpu, quads_gpu),
            text(turned_gpu),
            text(turned_quads_gpu),
            ratio(turned_gpu, turned_quads_gpu),
            text(mixed_gpu),
            text(emoji_gpu),
            normal.render_us.p50,
            turned.render_us.p50,
        );
    }
}

/// The flush rows' summary: per phase and scale, the draws of the
/// flush list and of its spaced reference (each at most 24, within 2 of
/// each other: `draws_ok`), and both encodes' p50, from the spinning run.
fn flush_summary(reports: &[PhaseReport]) {
    let scenes =
        ListStyle::FLUSH.map(|style| ListScene::with_style(ListSize::Rows2k, style).size_name());
    let find = |scene: &str, phase: Phase| {
        reports
            .iter()
            .find(|report| report.scene == scene && report.phase == phase)
    };
    let text = |value: Option<f64>| value.map_or_else(|| "off".to_owned(), |v| format!("{v:.2}"));
    for phase in ListScene::new(ListSize::Rows200).phases() {
        for (pair, styles) in scenes.chunks(2).zip(ListStyle::FLUSH.chunks(2)) {
            debug_assert_eq!(styles[0].rows, ListRows::Flush);
            let (Some(flush), Some(spaced)) = (find(pair[0], *phase), find(pair[1], *phase)) else {
                continue;
            };
            println!(
                "{FLUSH_FAMILY} summary phase={} scale={} draws_flush={} draws_spaced={} \
                 draws_ok={} instances_flush={} instances_spaced={} encode_us_p50_flush={} \
                 encode_us_p50_spaced={}",
                phase.name(),
                styles[0].scale.factor(),
                flush.draws,
                spaced.draws,
                flush.draws <= 24 && spaced.draws <= 24 && flush.draws.abs_diff(spaced.draws) <= 2,
                flush.instances,
                spaced.instances,
                text(flush.encode_us.map(|s| s.p50)),
                text(spaced.encode_us.map(|s| s.p50)),
            );
        }
    }
}

/// The damage family's name (`--family=damage`).
const DAMAGE: &str = "damage";

/// The rect caps the damage family measures, with the `metrics` feature;
/// without it, the renderer's own alone.
const DAMAGE_CAPS: [usize; 3] = [8, 16, 32];

/// The damage family: each tick drawn whole with `render_full`, then with
/// `render` at each of [`DAMAGE_CAPS`], then whole again (the control for
/// the GPU's clock moving between runs), paced and spinning, a line each;
/// then a summary per tick: the CPU p50 through `render` (or
/// `render_full`) and the GPU p50 of each and their sum, the cost the cap
/// is chosen on. The ticks: the rounded grid's and the line
/// grid's 100 scattered rewrites (`tick_scattered`), the cell board's 30
/// cells, and one and [`crate::scenes::list::TICK_ROWS`] list rows on
/// screen.
fn damage_main(shared: &Arc<DeviceShared>, frames: u32) {
    let ticks: [(MakeGrid, Phase); 5] = [
        (
            || Box::new(QuadGrid::with_style(GridSize::K145, QuadStyle::Rounded)),
            Phase::Tick,
        ),
        (|| Box::new(LineGrid::new()), Phase::Tick),
        (|| Box::new(CellBoard::new()), Phase::Tick),
        (
            || Box::new(ListScene::new(ListSize::Rows2k)),
            Phase::TickRow,
        ),
        (
            || Box::new(ListScene::new(ListSize::Rows2k)),
            Phase::TickRows,
        ),
    ];
    let caps: &[usize] = if cfg!(feature = "metrics") {
        &DAMAGE_CAPS
    } else {
        &[0]
    };
    let p50 = |spread: Option<Spread>| spread.map(|s| s.p50);
    let text = |value: Option<f64>| value.map_or_else(|| "none".to_owned(), |v| format!("{v:.3}"));
    for (grid, phase) in ticks {
        let mut run = SceneRun::with_grid(shared, grid(), GPU_TIMING_FRAMES);
        let full = run.phase(phase, Pacing::PacedSpin, frames);
        println!("{DAMAGE} cap=none {}", full.line());
        // The CPU through the renderer's call and the GPU p50, in ms, and
        // their sum.
        let cost = |report: &PhaseReport| {
            let cpu = report.render_us.p50 / 1e3;
            let gpu = p50(report.gpu_ms);
            (cpu, gpu, gpu.map(|gpu| cpu + gpu))
        };
        let (cpu, gpu, sum) = cost(&full);
        let mut summary = format!(
            "{DAMAGE} summary scene={}/{} phase={} full_cpu_ms={cpu:.3} full_gpu_ms={} \
             full_cost_ms={}",
            full.family,
            full.scene,
            phase.name(),
            text(gpu),
            text(sum)
        );
        run.set_damaged(true);
        for &cap in caps {
            #[cfg(feature = "metrics")]
            run.set_damage_rects(cap);
            let report = run.phase(phase, Pacing::PacedSpin, frames);
            let name = if cap == 0 {
                "default".to_owned()
            } else {
                cap.to_string()
            };
            println!("{DAMAGE} cap={name} {}", report.line());
            let (cpu, gpu, sum) = cost(&report);
            let _ = write!(
                summary,
                " cap{name}_cpu_ms={cpu:.3} cap{name}_gpu_ms={} cap{name}_cost_ms={} \
                 cap{name}_partial={} cap{name}_full={} cap{name}_px={}",
                text(gpu),
                text(sum),
                report.partial_frames,
                report.full_frames,
                report.damage_pixels / report.partial_frames.max(1)
            );
        }
        run.set_damaged(false);
        let after = run.phase(phase, Pacing::PacedSpin, frames);
        println!("{DAMAGE} cap=none_after {}", after.line());
        let (cpu, gpu, sum) = cost(&after);
        let _ = write!(
            summary,
            " after_cpu_ms={cpu:.3} after_gpu_ms={} after_cost_ms={}",
            text(gpu),
            text(sum)
        );
        println!("{summary}");
    }
}

/// The list phases whose cost must follow what changed, not the list.
pub const CROSSHAIR: [Phase; 3] = [Phase::Move, Phase::MoveFlat, Phase::Reshape];

/// The list scene's acceptance summary from its paced phases: per phase,
/// the draws at 2,000 and 200 rows (at most 24, within 2 of each other),
/// the encode p50 at both sizes (the larger against its bar) with the
/// per-run reference's at 2,000 rows beside it, the order-ring mismatches
/// and the wgpu allocations per frame at both sizes; then, for a move, a
/// flat move and a reshape, the encode and frame CPU p50 and the layering
/// work per frame at 2,000 and 20,000 rows (both lists run the same phases
/// before, so the same rows and panels are on screen), which should match
/// (`follows_change`: at most twice the entries walked at ten times the
/// rows); then the cost of one
/// draw, from the theme phase's layered and per-run frames (neither builds
/// lists there, so the difference is the draws: their recording, their
/// submit and their GPU time). It is the cost of a draw as the per-run
/// reference makes them, not of one plain draw: about two in three switch
/// pipeline (each row's runs alternate quads and lines), and they read
/// their records with `vs_direct` where the layered draws use
/// `vs_ordered`.
///
/// The bars are judged on the awake run (`paced_spin`), as the renderer's
/// paced bars are until the frame thread's user-interactive arm reports;
/// the sleeping run (`paced`) is printed beside it as a watch line.
fn list_summary(reports: &[PhaseReport]) {
    let find = |scene: &str, phase: Phase, pacing: Pacing, reference: bool| {
        reports.iter().find(|report| {
            report.scene == scene
                && report.phase == phase
                && report.pacing == pacing
                && report.reference == reference
        })
    };
    let p50 = |report: Option<&PhaseReport>| report.and_then(|r| r.encode_us).map(|s| s.p50);
    let text = |value: Option<f64>| value.map_or_else(|| "off".to_owned(), |v| format!("{v:.2}"));
    let (awake, asleep) = (Pacing::PacedSpin, Pacing::Paced);
    for phase in ListScene::new(ListSize::Rows200).phases() {
        let (Some(large), Some(small)) = (
            find("2k", *phase, awake, false),
            find("200", *phase, awake, false),
        ) else {
            continue;
        };
        let bar = match phase {
            Phase::FullTheme | Phase::FullScroll => Some(60.0),
            Phase::First | Phase::Resize => Some(250.0),
            _ => None,
        };
        let encode = p50(Some(large))
            .zip(p50(Some(small)))
            .map(|(large, small)| large.max(small));
        let meets = bar.zip(encode).map(|(bar, encode)| encode <= bar);
        let (reference, reference_asleep) = (
            find("2k", *phase, awake, true),
            find("2k", *phase, asleep, true),
        );
        println!(
            "{LIST} summary phase={} draws_2k={} draws_200={} draws_ok={} \
             encode_us_p50_2k={} encode_us_p50_200={} bar_us={} meets_bar={meets:?} \
             asleep_encode_us_p50_2k={} asleep_encode_us_p50_200={} \
             per_run_draws_2k={} per_run_encode_us_p50_2k={} \
             per_run_asleep_encode_us_p50_2k={} order_mismatches={} \
             wgpu_allocs_per_frame_2k={:.2} wgpu_allocs_per_frame_200={:.2}",
            phase.name(),
            large.draws,
            small.draws,
            large.draws <= 24 && small.draws <= 24 && large.draws.abs_diff(small.draws) <= 2,
            text(p50(Some(large))),
            text(p50(Some(small))),
            text(bar),
            text(p50(find("2k", *phase, asleep, false))),
            text(p50(find("200", *phase, asleep, false))),
            reference.map_or(0, |r| r.draws),
            text(p50(reference)),
            text(p50(reference_asleep)),
            large.order_mismatches + small.order_mismatches,
            large.wgpu_allocs_per_frame(),
            small.wgpu_allocs_per_frame(),
        );
    }
    for phase in &CROSSHAIR {
        let (Some(large), Some(small)) = (
            find("20k", *phase, awake, false),
            find("2k", *phase, awake, false),
        ) else {
            continue;
        };
        // Footprints, offsets and entries walked, per frame.
        let per_frame = |report: &PhaseReport| {
            let frames = f64::from(report.frames.max(1));
            [
                report.footprint_writes,
                report.layer_writes,
                report.entries_walked,
            ]
            .map(|work| work as f64 / frames)
        };
        let (two, twenty) = (per_frame(small), per_frame(large));
        println!(
            "{LIST} scaling phase={} encode_us_p50_2k={} encode_us_p50_20k={} \
             frame_cpu_us_p50_2k={:.2} frame_cpu_us_p50_20k={:.2} \
             footprints_per_frame_2k={:.2} footprints_per_frame_20k={:.2} \
             layers_per_frame_2k={:.2} layers_per_frame_20k={:.2} \
             walked_per_frame_2k={:.2} walked_per_frame_20k={:.2} follows_change={}",
            phase.name(),
            text(p50(Some(small))),
            text(p50(Some(large))),
            small.frame_cpu_us.p50,
            large.frame_cpu_us.p50,
            two[0],
            twenty[0],
            two[1],
            twenty[1],
            two[2],
            twenty[2],
            twenty[2] <= 2.0 * two[2].max(1.0),
        );
    }
    for pacing in [awake, asleep] {
        let (Some(layered), Some(per_run)) = (
            find("2k", Phase::FullTheme, pacing, false),
            find("2k", Phase::FullTheme, pacing, true),
        ) else {
            continue;
        };
        let draws = f64::from(per_run.draws.saturating_sub(layered.draws).max(1));
        let encode = p50(Some(per_run))
            .zip(p50(Some(layered)))
            .map(|(per_run, layered)| (per_run - layered) * 1e3 / draws);
        let frame = (per_run.frame_cpu_us.p50 - layered.frame_cpu_us.p50) * 1e3 / draws;
        let gpu = per_run
            .gpu_ms
            .zip(layered.gpu_ms)
            .map(|(per_run, layered)| (per_run.p50 - layered.p50) * 1e6 / draws);
        println!(
            "{LIST} draw_cost phase=full_theme pacing={} draws={}..{} encode_ns_per_draw={} \
             frame_cpu_ns_per_draw={frame:.2} gpu_ns_per_draw={}",
            pacing.name(),
            layered.draws,
            per_run.draws,
            text(encode),
            text(gpu)
        );
    }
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
    let (mut rss, mut structure, mut draw_list, mut encode, mut peak, mut last) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), 0, None);
    let (mut fewest, mut most) = (u32::MAX, 0);
    for sample in 0..seconds.div_ceil(every) {
        let report = run.phase(phase, Pacing::PacedSpin, frames);
        let kb = resident_kb();
        rss.extend(kb);
        structure.extend(report.structure_us.map(|spread| spread.p50));
        draw_list.extend(report.draw_list_us.map(|spread| spread.p50));
        encode.extend(report.encode_us.map(|spread| spread.p50));
        (fewest, most) = (fewest.min(report.draws), most.max(report.draws));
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
         slab_grows={} structure_us_per_change_p50={:?} draw_list_us_p50={:?} \
         encode_us_p50={:?} draws={} draws_sampled={fewest}..{most}",
        size.name(),
        last.high_water_bytes,
        store.over_budget,
        store.not_drawn,
        store.slab_grows,
        Spread::of(&mut structure).map(|spread| spread.p50),
        Spread::of(&mut draw_list).map(|spread| spread.p50),
        Spread::of(&mut encode).map(|spread| spread.p50),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Each entry of the scenes table is of the family it is listed under,
    /// so a `--family` run, which filters on the table before it builds a
    /// scene, runs every scene of that family (F-774). Builds each scene on
    /// the CPU; no device.
    #[test]
    fn each_listed_scene_is_of_its_listed_family() {
        for (name, grid) in scenes() {
            let grid = grid();
            assert_eq!(
                grid.family(),
                name,
                "scene {} is listed under the wrong family",
                grid.size_name()
            );
        }
    }

    /// `--family` takes every listed family and `damage`, and refuses a
    /// name no scene has (the run would build nothing and exit 0).
    #[test]
    fn an_unlisted_family_is_refused() {
        for name in [
            QuadStyle::Flat.name(),
            QuadStyle::Rounded.name(),
            LINES,
            GLYPHS,
            LIST,
            FLUSH_FAMILY,
            KEYS,
            DAMAGE,
        ] {
            assert!(known_family(name), "{name} is a family");
        }
        for name in ["", "line", "ui/lists", "list", "glyph"] {
            assert!(!known_family(name), "{name:?} is no family");
        }
    }
}
