//! The glyph read in the demo window (feature `first-light-glyphs`, F-351).
//!
//! - **Main thread**, as the measured window opens ([`GlyphDevice`]): the
//!   device's raster worker, started once through kui-app's `testing`
//!   accessor (the product's thread, source and QoS), over IBM Plex Sans;
//!   the scene's keys at the window's scale, their prewarm, and a wait for
//!   it to land, so the ASCII keys are resident from the first frame. The
//!   worker is kept until the process ends, after every file is written.
//! - **Frame thread** ([`GlyphCore`]): the scene's frames (no bars, no
//!   crosshair), the window's glyph counters read once after each apply
//!   and differenced into the frame's record (the window does not count
//!   its glyph records, a scan of every delta: the headless scene test
//!   checks that no run is transformed), and the landing frames: the
//!   renderer's glyph waker signals the frame thread's wake slot with a
//!   `WakeReason::PAINT` signal, as kui-app's window does, and the core asks for a frame
//!   while a landing waits.
//! - **The echo's key presses** (`--echo-arm input`, [`post_keys`]): a
//!   thread posts a key press through the window's own event channel at
//!   each due time, stamped at the post.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use kui_app::testing::{GlyphWorkerGuard, start_glyph_worker};
use kui_frame::ControlFlow;
use kui_frame::timings::stamp_ns;
use kui_host::app::wake::{WakeReason, WakeSlot};
use kui_host::event::{TrySendError, WindowEvent as HostEvent, WindowEventTx};
use kui_host::input::{EventTimestamp, InputEvent, Key, KeyboardEvent, Modifiers, PhysicalKey};
use kui_records::FrameDelta;
use kui_render::{AtlasStats, DeviceShared, GlyphStats, WindowRenderer};
use kui_text::FontLibrary;
use serde_json::json;

use super::super::args::{Args, ECHO_MS, EchoArm, Scene};
use super::super::glyph_read::{Echo as EchoMark, GlyphFrame, GlyphSummary};
use super::super::glyph_scene::{self, Echo, GlyphKeys, Scroll};
use super::super::record::FrameRecord;
use super::super::scene::BarSchedule;
use super::Bridge;

/// The longest the measured window waits for its prewarm to land.
const PREWARM_WAIT: Duration = Duration::from_secs(10);

/// What a glyph frame costs beyond the demo's, for the run's files.
const GLYPH_COSTS: &str = "per frame: the scene's slot assignments and line rewrites (a reused \
    record buffer), one copy of the window's counters after the apply and its difference from \
    the previous copy, and the renderer's `metrics` clock reads (the first-use wait's two among \
    them); no bars and no crosshair. Per late landing: the raster worker calls the renderer's \
    glyph waker, which signals the frame thread's wake slot (a WakeReason::PAINT signal). With \
    --echo-arm input: a thread posts one key press per edit through the window's event channel.";

/// The read's device-wide part: the raster worker and the fonts.
pub(super) struct GlyphDevice {
    _worker: GlyphWorkerGuard,
    fonts: Arc<FontLibrary>,
}

impl GlyphDevice {
    /// Start `shared`'s raster worker over IBM Plex Sans.
    pub(super) fn start(shared: &Arc<DeviceShared>) -> Result<Self, String> {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let worker = start_glyph_worker(shared, &fonts)
            .ok_or("the device's raster worker did not start (one runs already, or no thread)")?;
        Ok(Self {
            _worker: worker,
            fonts,
        })
    }

    /// The scene's keys at `scale`, their prewarm queued and landed, and a
    /// note of both for the run's files.
    pub(super) fn keys(
        &self,
        shared: &DeviceShared,
        scale: f32,
    ) -> Result<(GlyphKeys, serde_json::Value), String> {
        let start = Instant::now();
        let keys = GlyphKeys::shape(&self.fonts, scale);
        key_sets(&keys, scale)?;
        let rastered = shared.glyph_atlas_stats().rastered;
        let queued = shared.prewarm_glyphs(keys.prewarm());
        loop {
            let atlas = shared.glyph_atlas_stats();
            if atlas.queued == 0 && atlas.rastered - rastered >= u64::from(queued) {
                break;
            }
            if start.elapsed() > PREWARM_WAIT {
                return Err(format!(
                    "the prewarm did not land in {PREWARM_WAIT:?}: {atlas:?}"
                ));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let note = json!({
            "font": kui_text::testing::PLEX_SANS_FAMILY,
            "scroll_pt": glyph_scene::SCROLL_PT,
            "echo_pt": glyph_scene::ECHO_PT,
            "scroll_keys": keys.scroll.len(),
            "echo_ascii_keys": keys.echo_ascii.len(),
            "echo_pool_keys": keys.echo_pool.len(),
            "prewarm_queued": queued,
            "prewarm_landed_ms": start.elapsed().as_secs_f64() * 1e3,
        });
        Ok((keys, note))
    }
}

/// Whether each of `keys`' sets has a key: the scenes index them by
/// remainder, so an empty one is refused when the window opens, not met
/// on the frame thread.
pub(super) fn key_sets(keys: &GlyphKeys, scale: f32) -> Result<(), String> {
    if keys.scroll.is_empty() || keys.echo_ascii.is_empty() || keys.echo_pool.is_empty() {
        return Err(format!(
            "a glyph scene's key set is empty at scale {scale}: scroll {}, ASCII {}, pool {}",
            keys.scroll.len(),
            keys.echo_ascii.len(),
            keys.echo_pool.len()
        ));
    }
    Ok(())
}

/// The echo's due times, in both arms: an edit every [`ECHO_MS`], each
/// idle jittered by 0 to one refresh period (`period_ns`) with the echo's
/// seed ([`Args::echo_jitter_seed`]), so the edits fall at every phase of
/// the display's refresh, not at one.
pub(super) fn echo_schedule(args: &Args, period_ns: u64) -> BarSchedule {
    BarSchedule::new(0, Some(ECHO_MS), 1).with_jitter(Some(args.echo_jitter_seed()), period_ns)
}

/// The scene's frames.
enum Work {
    Scroll(Scroll),
    Echo(Echo),
}

/// The frame thread's part of the read.
pub(super) struct GlyphCore {
    keys: GlyphKeys,
    note: serde_json::Value,
    work: Work,
    arm: EchoArm,
    scale: f32,
    wait: Duration,
    /// The scripted echo's due times, and the frame thread's first sight
    /// of the next one due (its wake).
    schedule: BarSchedule,
    /// The echo's jitter seed (both arms), and its span: one refresh
    /// period (0, no jitter, when no display period is known).
    seed: u64,
    span_ns: u64,
    wake_ns: Option<u64>,
    /// The newest injected key press no frame has answered, its stamp.
    pending: Option<u64>,
    /// The window's glyph counters after the previous apply, and at the
    /// first frame's start; the atlas's there.
    prev: GlyphStats,
    first: Option<GlyphStats>,
    atlas_first: Option<AtlasStats>,
    /// The window's resync requests and row errors at the core's start:
    /// one in the run means a frame drew less than the scene.
    errors_first: (u64, u64),
    rescaled: bool,
}

impl GlyphCore {
    /// The read for `args`' scene on a window at `scale` whose display's
    /// period is `period_ns`, drawn by `window`, woken through `wake`.
    pub(super) fn new(
        args: &Args,
        (keys, note): (GlyphKeys, serde_json::Value),
        scale: f32,
        period_ns: u64,
        window: &mut WindowRenderer,
        wake: &Arc<WakeSlot>,
    ) -> Self {
        let wake = Arc::clone(wake);
        window.set_glyph_waker(move || wake.signal(WakeReason::PAINT));
        Self {
            keys,
            note,
            work: if args.scene == Scene::GlyphsEcho {
                Work::Echo(Echo::new(scale))
            } else {
                Work::Scroll(Scroll::new(scale))
            },
            arm: args.echo_arm,
            scale,
            wait: args.first_use_wait(),
            schedule: echo_schedule(args, period_ns),
            seed: args.echo_jitter_seed(),
            span_ns: period_ns,
            wake_ns: None,
            pending: None,
            prev: window.counters().glyphs,
            first: None,
            atlas_first: None,
            errors_first: errors(window),
            rescaled: false,
        }
    }

    /// The first frame starts at `start_ns`: the run's counts start here.
    pub(super) fn start(&mut self, start_ns: u64, shared: &DeviceShared) {
        self.first = Some(self.prev);
        self.atlas_first = Some(shared.glyph_atlas_stats());
        self.schedule.start(start_ns);
    }

    /// An injected key press, stamped at `stamp_ns`. Whether the echo
    /// takes it.
    pub(super) fn key_press(&mut self, stamp_ns: u64) -> bool {
        let echo = matches!(self.work, Work::Echo(_)) && self.arm == EchoArm::Input;
        if echo {
            self.pending = Some(stamp_ns);
        }
        echo
    }

    /// The window's scale changed: the renderer draws at the new one, and
    /// the read is void (its keys are the old scale's).
    pub(super) fn rescale(&mut self, scale: f32, window: &mut WindowRenderer) {
        window.set_scale(scale);
        self.rescaled |= scale != self.scale;
    }

    /// When the scene next wants a frame, at `now_ns`; `landing` when
    /// rasters wait to be shown.
    pub(super) fn next_wake(&mut self, now_ns: u64, landing: bool) -> ControlFlow {
        let due = match &mut self.work {
            Work::Scroll(scroll) => scroll.wake(now_ns),
            Work::Echo(_) if self.arm == EchoArm::Input => Some(u64::MAX),
            Work::Echo(_) if self.schedule.due(now_ns) => {
                if self.wake_ns.is_none() {
                    self.wake_ns = Some(now_ns);
                }
                None
            }
            Work::Echo(_) => self.schedule.next_due_ns(),
        };
        match due {
            _ if landing => ControlFlow::Continue,
            None => ControlFlow::Continue,
            Some(u64::MAX) => ControlFlow::Break,
            Some(due) => ControlFlow::WaitUntil(super::instant_of(due)),
        }
    }

    /// Build the frame that starts at `start_ns` (`full`: a FULL one) into
    /// `delta`, apply it to `window`, and record its glyph work.
    pub(super) fn frame(
        &mut self,
        record: &mut FrameRecord,
        (start_ns, full): (u64, bool),
        window: &mut WindowRenderer,
        delta: &mut FrameDelta,
    ) {
        if full {
            glyph_scene::full(self.scale, delta);
        }
        let mut echo = None;
        match &mut self.work {
            Work::Scroll(scroll) => {
                scroll.frame(&self.keys, start_ns, delta);
            }
            Work::Echo(edits) => {
                if full {
                    edits.dropped();
                }
                let stamp = if self.arm == EchoArm::Input {
                    self.pending.take()
                } else if self.schedule.due(start_ns) {
                    let took = self.schedule.took(start_ns);
                    record.demand_ns = took.demand_ns;
                    record.wake_ns = took.demand_ns.and(self.wake_ns.take());
                    took.demand_ns
                } else {
                    None
                };
                echo = stamp.and_then(|stamp_ns| {
                    let kind = edits.edit(&self.keys, delta)?;
                    Some(EchoMark { kind, stamp_ns })
                });
            }
        }
        window.apply(delta);
        let now = window.counters().glyphs;
        record.glyph = Some(GlyphFrame {
            full,
            echo,
            ..GlyphFrame::between(&self.prev, &now)
        });
        self.prev = now;
    }

    /// The run's glyph summary and its files' part, read from `window`
    /// and `shared` at the end; why the read is void, if it is.
    pub(super) fn files(
        &self,
        frames: &[FrameRecord],
        window: &WindowRenderer,
        shared: &DeviceShared,
    ) -> (GlyphSummary, serde_json::Value) {
        let now = window.counters().glyphs;
        let first = self.first.unwrap_or(now);
        let run_waits = now.wait_times.since(&first.wait_times);
        let wait_ns = u64::try_from(self.wait.as_nanos()).unwrap_or(u64::MAX);
        let mut summary = GlyphSummary::of(frames, wait_ns, &run_waits);
        let atlas = shared.glyph_atlas_stats();
        let before = self.atlas_first.unwrap_or(atlas);
        if atlas.qos_failures > 0 {
            summary
                .refused
                .push("the raster worker's thread did not get its QoS class".to_owned());
        }
        if self.rescaled {
            summary
                .refused
                .push("the window's scale changed: the keys are the opening scale's".to_owned());
        }
        let (resyncs, row_errors) = errors(window);
        let (resyncs, row_errors) = (
            resyncs - self.errors_first.0,
            row_errors - self.errors_first.1,
        );
        if resyncs + row_errors > 0 {
            summary.refused.push(format!(
                "the renderer asked for {resyncs} resyncs and met {row_errors} row errors: frames \
                 drew less than the scene"
            ));
        }
        let atlas_json = json!({
            "rastered": atlas.rastered - before.rastered,
            "raster_ns": atlas.raster_ns - before.raster_ns,
            "rasters": atlas.rasters - before.rasters,
            "raster_bytes": atlas.raster_bytes - before.raster_bytes,
            "first_use": atlas.first_use - before.first_use,
            "abandoned": atlas.abandoned - before.abandoned,
            "frame_grows": atlas.frame_grows - before.frame_grows,
            "atlas_full": atlas.atlas_full - before.atlas_full,
            "too_large": atlas.too_large - before.too_large,
            "unknown_face": atlas.unknown_face - before.unknown_face,
            "raster_failed": atlas.raster_failed - before.raster_failed,
            "color_failed": atlas.color_failed - before.color_failed,
            "budget_cuts": atlas.budget_cuts - before.budget_cuts,
            "color_resident": atlas.color_resident,
            "color_bytes": atlas.color_bytes,
            "rgba_budget": atlas.rgba_budget,
            "malformed": atlas.malformed - before.malformed,
            "qos_failures": atlas.qos_failures,
            "queued_at_end": atlas.queued,
            "heap_used": atlas.heap_used,
            "heap_bytes": atlas.heap_bytes,
            "note": "counts from the first frame's start to the files' writing, but \
                qos_failures, queued_at_end and the heap's gauges, which are the device's",
        });
        let wait_buckets = run_waits.buckets;
        let files = json!({
            "keys": self.note,
            "first_use_wait_us": self.wait.as_micros() as u64,
            "scale": self.scale,
            "echo_arm": format!("{:?}", self.arm),
            "echo_jitter_seed": self.seed,
            "echo_jitter_span_ns": self.span_ns,
            "resync_requests": resyncs,
            "row_errors": row_errors,
            "waker": "the renderer's glyph waker signals the frame thread's wake slot (Paint), \
                as kui-app's window does",
            "atlas": atlas_json,
            "wait_times_buckets": wait_buckets,
            "costs": GLYPH_COSTS,
            "summary": &summary,
        });
        (summary, files)
    }
}

/// The window's resync requests and row errors so far.
fn errors(window: &WindowRenderer) -> (u64, u64) {
    let counters = window.counters();
    (counters.resync_requests, counters.row_errors)
}

/// Post a key press through `events` at each of `schedule`'s due times
/// ([`echo_schedule`]), from the window's show until its run ends, each
/// stamped at its post.
pub(super) fn post_keys(events: WindowEventTx, bridge: Arc<Bridge>, mut schedule: BarSchedule) {
    while bridge.shown_ns.load(Ordering::Acquire) == 0 {
        if bridge.abort.load(Ordering::Acquire) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    schedule.start(stamp_ns(Instant::now()));
    loop {
        let due = schedule.next_due_ns().unwrap_or(0);
        let wait = super::instant_of(due).saturating_duration_since(Instant::now());
        std::thread::sleep(wait);
        if bridge.end_ns.load(Ordering::Acquire) != 0 || bridge.abort.load(Ordering::Acquire) {
            return;
        }
        let now = Instant::now();
        let press = KeyboardEvent::Pressed {
            key: Key::Character('e'),
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::default(),
            repeat: false,
            text: None,
            command: None,
        };
        let event = HostEvent::Input(InputEvent::Keyboard {
            event: press,
            timestamp: EventTimestamp::new(now, now, 0),
        });
        // A full queue refuses this press only (the run counts the echo
        // it lacks); a closed one ends the posts.
        if let Err(TrySendError::Closed(_)) = events.send(event) {
            return;
        }
        schedule.took(stamp_ns(now));
    }
}
