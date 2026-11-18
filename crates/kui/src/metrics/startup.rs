//! The process startup timeline (PERF-37, recommendation 1).
//!
//! One timeline per process ([`StartupTimeline::global`]) holds the first
//! occurrence of each [`StartupStage`] as the time since the first stamp
//! taken, normally [`StartupStage::ProcessStart`] in `App::new`. A stamp
//! after a stage's first costs one relaxed atomic load and no clock read.
//! Windowed `AppReport`s carry the stamps (`kui_perf_schema::StartupTimeline`)
//! as an ordered list, so a later stage needs no schema change. The first
//! window's show and visibility report are stamped here, like its creation;
//! any later window's (a window shown, or shown without a frame) belong on
//! `WindowTimings`.
//!
//! The stamps are write-only: nothing reads them to gate, pace or schedule.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// A point in a KUI app's startup, stamped once per process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StartupStage {
    /// `App::new`: the earliest point KUI runs, and the timeline's origin.
    ProcessStart,
    /// `GraphicsContext::new` returned: adapter, device and font database.
    GraphicsReady,
    /// The first native window exists (winit returned it).
    WindowCreated,
    /// The first window was asked to show (`set_visible(true)`). `metrics`
    /// builds only.
    WindowShown,
    /// The system first reported a window visible (`Occluded(false)`), the
    /// earliest wgpu hands out a drawable. `metrics` builds only.
    WindowVisible,
    /// The first frame was published to a render thread.
    FirstPublish,
    /// The first present returned on a render thread.
    FirstPresent,
    /// The device's pipeline set finished its first prewarm: every pipeline
    /// of the guessed surface format. Never stamped if the set has no worker
    /// thread to build them ahead.
    PipelinesPrewarmed,
}

impl StartupStage {
    /// Every stage, in declaration order (the order reports list them in).
    pub const ALL: [Self; 8] = [
        Self::ProcessStart,
        Self::GraphicsReady,
        Self::WindowCreated,
        Self::WindowShown,
        Self::WindowVisible,
        Self::FirstPublish,
        Self::FirstPresent,
        Self::PipelinesPrewarmed,
    ];

    /// The stage's name in reports (snake_case).
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ProcessStart => "process_start",
            Self::GraphicsReady => "graphics_ready",
            Self::WindowCreated => "window_created",
            Self::WindowShown => "window_shown",
            Self::WindowVisible => "window_visible",
            Self::FirstPublish => "first_publish",
            Self::FirstPresent => "first_present",
            Self::PipelinesPrewarmed => "pipelines_prewarmed",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// No stamp yet.
const UNSET: u64 = u64::MAX;

/// First-occurrence stamps of the [`StartupStage`]s, in nanoseconds since
/// the first stamp.
#[derive(Debug)]
pub struct StartupTimeline {
    origin: OnceLock<Instant>,
    stamps: [AtomicU64; StartupStage::ALL.len()],
}

impl StartupTimeline {
    /// An empty timeline. The app uses [`Self::global`]; tests build their
    /// own.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            origin: OnceLock::new(),
            stamps: [const { AtomicU64::new(UNSET) }; StartupStage::ALL.len()],
        }
    }

    /// The process's timeline.
    #[must_use]
    pub fn global() -> &'static Self {
        static GLOBAL: StartupTimeline = StartupTimeline::new();
        &GLOBAL
    }

    /// Stamp `stage` now if it has no stamp yet. Returns whether this call
    /// stamped it. After the first, a call reads no clock.
    pub fn stamp(&self, stage: StartupStage) -> bool {
        if self.stamps[stage.index()].load(Ordering::Relaxed) != UNSET {
            return false;
        }
        self.stamp_at(stage, Instant::now())
    }

    /// Stamp `stage` at `at` if it has no stamp yet. The first stamp of the
    /// timeline is its origin; an instant before the origin reads zero.
    pub fn stamp_at(&self, stage: StartupStage, at: Instant) -> bool {
        let slot = &self.stamps[stage.index()];
        if slot.load(Ordering::Relaxed) != UNSET {
            return false;
        }
        let origin = *self.origin.get_or_init(|| at);
        let nanos = u64::try_from(at.saturating_duration_since(origin).as_nanos())
            .unwrap_or(UNSET - 1)
            .min(UNSET - 1);
        slot.compare_exchange(UNSET, nanos, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    }

    /// Time from the origin to `stage`, if it was stamped.
    #[must_use]
    pub fn elapsed(&self, stage: StartupStage) -> Option<Duration> {
        let nanos = self.stamps[stage.index()].load(Ordering::Relaxed);
        (nanos != UNSET).then(|| Duration::from_nanos(nanos))
    }

    /// The stamped stages with their times, in [`StartupStage::ALL`] order.
    pub fn stamped(&self) -> impl Iterator<Item = (StartupStage, Duration)> + '_ {
        StartupStage::ALL
            .into_iter()
            .filter_map(|stage| self.elapsed(stage).map(|elapsed| (stage, elapsed)))
    }
}

impl Default for StartupTimeline {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn the_first_stamp_is_the_origin() {
        let timeline = StartupTimeline::new();
        let origin = Instant::now();
        assert!(timeline.stamp_at(StartupStage::ProcessStart, origin));
        assert!(timeline.stamp_at(StartupStage::GraphicsReady, origin + 5 * MS));
        assert_eq!(
            timeline.elapsed(StartupStage::ProcessStart),
            Some(Duration::ZERO)
        );
        assert_eq!(timeline.elapsed(StartupStage::GraphicsReady), Some(5 * MS));
        assert_eq!(timeline.elapsed(StartupStage::FirstPresent), None);
    }

    #[test]
    fn a_stage_keeps_its_first_stamp() {
        let timeline = StartupTimeline::new();
        let origin = Instant::now();
        assert!(timeline.stamp_at(StartupStage::ProcessStart, origin));
        assert!(timeline.stamp_at(StartupStage::FirstPresent, origin + 3 * MS));
        assert!(!timeline.stamp_at(StartupStage::FirstPresent, origin + 9 * MS));
        assert!(!timeline.stamp(StartupStage::FirstPresent));
        assert_eq!(timeline.elapsed(StartupStage::FirstPresent), Some(3 * MS));
    }

    #[test]
    fn an_instant_before_the_origin_reads_zero() {
        let timeline = StartupTimeline::new();
        let origin = Instant::now();
        assert!(timeline.stamp_at(StartupStage::ProcessStart, origin + 10 * MS));
        assert!(timeline.stamp_at(StartupStage::WindowCreated, origin));
        assert_eq!(
            timeline.elapsed(StartupStage::WindowCreated),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn stamped_lists_stages_in_declaration_order() {
        let timeline = StartupTimeline::new();
        let origin = Instant::now();
        timeline.stamp_at(StartupStage::ProcessStart, origin);
        timeline.stamp_at(StartupStage::FirstPublish, origin + 7 * MS);
        timeline.stamp_at(StartupStage::GraphicsReady, origin + 2 * MS);
        let stamped: Vec<_> = timeline.stamped().collect();
        assert_eq!(
            stamped,
            [
                (StartupStage::ProcessStart, Duration::ZERO),
                (StartupStage::GraphicsReady, 2 * MS),
                (StartupStage::FirstPublish, 7 * MS),
            ]
        );
    }

    #[test]
    fn stage_names_are_unique_snake_case() {
        let mut names = std::collections::BTreeSet::new();
        for stage in StartupStage::ALL {
            let name = stage.name();
            assert!(
                !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "{name}"
            );
            assert!(names.insert(name), "{name} twice");
        }
    }

    #[test]
    fn pipelines_prewarmed_is_the_last_stage() {
        assert_eq!(StartupStage::ALL.len(), 8);
        assert_eq!(StartupStage::ALL[7], StartupStage::PipelinesPrewarmed);
        assert_eq!(
            StartupStage::PipelinesPrewarmed.name(),
            "pipelines_prewarmed"
        );
    }

    #[test]
    fn every_stage_indexes_its_own_place_in_all() {
        for (place, stage) in StartupStage::ALL.into_iter().enumerate() {
            assert_eq!(stage.index(), place, "{}", stage.name());
        }
    }

    #[test]
    fn the_app_stamps_process_start_on_the_global_timeline() {
        let _app = crate::App::new();
        assert!(
            StartupTimeline::global()
                .elapsed(StartupStage::ProcessStart)
                .is_some()
        );
        assert!(std::ptr::eq(
            StartupTimeline::global(),
            StartupTimeline::global()
        ));
    }
}
