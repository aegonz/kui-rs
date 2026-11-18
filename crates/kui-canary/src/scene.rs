//! Scene identity, frame populations, tiers, scripts and the [`CanaryScene`] contract.

use std::sync::Arc;
use std::time::Duration;

use kui::LatencyProfile;
use kui::layout::Rect;
use kui_perf_harness::Scene;
use serde::{Deserialize, Serialize};

use crate::probe::ReplicaReadings;
use crate::weights::ReplicaWeights;

/// One frame of the offscreen tiers: 60 Hz virtual time, as in `run_offscreen`.
pub const FRAME_DT: Duration = Duration::from_micros(16_667);

/// Virtual time at the end of offscreen `frame`.
pub fn frame_elapsed(frame: u64) -> Duration {
    FRAME_DT * u32::try_from(frame.saturating_add(1)).unwrap_or(u32::MAX)
}

/// The replica windows' default font family: client-app's App default
/// (`src/app/bootstrap.rs:50`). RS-05 lays text out in it, and T3 windows
/// open with it.
pub const REPLICA_FONT_FAMILY: &str = "JetBrainsMono Nerd Font";

/// The replica and canary scenes (RS-01 to RS-08) and the certifying
/// workload scenes (B1-B5, `workloads.md` §5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneId {
    /// RS-01 `replica_charts_live`: Charts tab, live ticks and crosshair.
    Rs01,
    /// RS-02 `replica_replay`: replay and scrub at 1x, 4x and 16x.
    Rs02,
    /// RS-03 `replica_idle_spinner`: spinner, idle windows, sparse feeds.
    Rs03,
    /// RS-04 `replica_workspace_tabs`: the dashboard workspace tabs.
    Rs04,
    /// RS-05 `replica_cold_first_use`: the T1 fresh-process tier.
    Rs05,
    /// RS-06 `replica_live_resize`: live resize of the main window.
    Rs06,
    /// RS-07 `canary_table_100k`: forward-looking 100k-row table.
    Rs07,
    /// RS-08 `canary_two_windows`: forward-looking two-window interference.
    Rs08,
    /// B1 `tui_dense_live` (W1): six dense live charts under zoom and feed sweeps.
    B1DenseLive,
    /// B2 `tui_chart_manipulation` (W2): B1 under crosshair, pan, pinch, axis drag and backfill.
    B2ChartManipulation,
    /// B3 `tui_replay_group` (W3): a four-chart replay group from 1x to 1024x.
    B3ReplayGroup,
    /// B4 `tui_scrub_seek` (W4): scrub drags over 100k-bar decks, commits and landings.
    B4ScrubSeek,
}

impl SceneId {
    /// All scenes in order.
    pub const ALL: [Self; 12] = [
        Self::Rs01,
        Self::Rs02,
        Self::Rs03,
        Self::Rs04,
        Self::Rs05,
        Self::Rs06,
        Self::Rs07,
        Self::Rs08,
        Self::B1DenseLive,
        Self::B2ChartManipulation,
        Self::B3ReplayGroup,
        Self::B4ScrubSeek,
    ];

    /// The spec name (`kui-120hz-frame-budget.md` §5.3).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rs01 => "replica_charts_live",
            Self::Rs02 => "replica_replay",
            Self::Rs03 => "replica_idle_spinner",
            Self::Rs04 => "replica_workspace_tabs",
            Self::Rs05 => "replica_cold_first_use",
            Self::Rs06 => "replica_live_resize",
            Self::Rs07 => "canary_table_100k",
            Self::Rs08 => "canary_two_windows",
            Self::B1DenseLive => "tui_dense_live",
            Self::B2ChartManipulation => "tui_chart_manipulation",
            Self::B3ReplayGroup => "tui_replay_group",
            Self::B4ScrubSeek => "tui_scrub_seek",
        }
    }

    /// The spec code, `RS-0n` or `Bn`.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Rs01 => "RS-01",
            Self::Rs02 => "RS-02",
            Self::Rs03 => "RS-03",
            Self::Rs04 => "RS-04",
            Self::Rs05 => "RS-05",
            Self::Rs06 => "RS-06",
            Self::Rs07 => "RS-07",
            Self::Rs08 => "RS-08",
            Self::B1DenseLive => "B1",
            Self::B2ChartManipulation => "B2",
            Self::B3ReplayGroup => "B3",
            Self::B4ScrubSeek => "B4",
        }
    }

    /// The CLI and file-name form, `rs0n` or `bn`.
    pub const fn short(self) -> &'static str {
        match self {
            Self::Rs01 => "rs01",
            Self::Rs02 => "rs02",
            Self::Rs03 => "rs03",
            Self::Rs04 => "rs04",
            Self::Rs05 => "rs05",
            Self::Rs06 => "rs06",
            Self::Rs07 => "rs07",
            Self::Rs08 => "rs08",
            Self::B1DenseLive => "b1",
            Self::B2ChartManipulation => "b2",
            Self::B3ReplayGroup => "b3",
            Self::B4ScrubSeek => "b4",
        }
    }

    /// Parse `RS-01`, `rs01` or `replica_charts_live`.
    pub fn parse(text: &str) -> Option<Self> {
        let wanted = text.trim().to_ascii_lowercase().replace('-', "");
        Self::ALL
            .into_iter()
            .find(|id| wanted == id.short() || wanted == id.name())
    }
}

/// The frame population a sample belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FramePopulation {
    /// A renderer's first frame.
    FirstFrame,
    /// Live-feed frames without input.
    LiveTick,
    /// Crosshair frames (pointer input, sections cached).
    Crosshair,
    /// T2: every pixel repainted.
    FullDamage,
    /// T2: nothing changed.
    Empty,
    /// T2: a section changed and repaints uncached.
    SectionChange,
    /// The first cache-hit frame after a section change (MR-07).
    Population,
    /// Replay playback.
    Replay,
    /// Replay paused.
    Paused,
    /// A warm tab switch.
    TabSwitch,
    /// The frame after a tab switch.
    TabFollowUp,
    /// The first show of a tab.
    TabFirstShow,
    /// Frames between transitions.
    Steady,
    /// Live-resize frames.
    Resize,
    /// Table wheel and momentum frames.
    Wheel,
    /// Table thumb-drag frames.
    ThumbDrag,
    /// Table frames that picked up an upsert.
    Upsert,
    /// T2: a full-screen table frame.
    TableFull,
    /// Idle windows.
    Idle,
    /// A synthetic transition.
    Transition,
    /// B1 frames at 80 visible bars.
    #[serde(rename = "zoom_80")]
    Zoom80,
    /// B1 frames at 500 visible bars.
    #[serde(rename = "zoom_500")]
    Zoom500,
    /// B1 frames at 2,000 visible bars.
    #[serde(rename = "zoom_2000")]
    Zoom2000,
    /// A frame that applied a 500-bar snapshot replacement.
    SnapshotReplace,
    /// B2 crosshair frames at 1000 Hz (several moves per frame).
    CrosshairBurst,
    /// B2 trackpad pan frames.
    Pan,
    /// B2 frames of the pan's momentum tail.
    PanMomentum,
    /// B2 pinch-zoom frames.
    Pinch,
    /// B2 price-axis drag frames.
    AxisDrag,
    /// The B2 frame that lands six 500-bar backfill pages.
    BackfillLanding,
    /// B3 playback at 1x.
    #[serde(rename = "replay_1x")]
    Replay1x,
    /// B3 playback at 16x.
    #[serde(rename = "replay_16x")]
    Replay16x,
    /// B3 playback at 64x.
    #[serde(rename = "replay_64x")]
    Replay64x,
    /// B3 playback at 1024x.
    #[serde(rename = "replay_1024x")]
    Replay1024x,
    /// B3 skip-quiet playback.
    SkipQuiet,
    /// B4 frames of a scrub drag's preview.
    SeekPreview,
    /// A B4 frame in which an acquisition result landed.
    SeekLanding,
}

impl FramePopulation {
    /// The snake_case name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::FirstFrame => "first_frame",
            Self::LiveTick => "live_tick",
            Self::Crosshair => "crosshair",
            Self::FullDamage => "full_damage",
            Self::Empty => "empty",
            Self::SectionChange => "section_change",
            Self::Population => "population",
            Self::Replay => "replay",
            Self::Paused => "paused",
            Self::TabSwitch => "tab_switch",
            Self::TabFollowUp => "tab_follow_up",
            Self::TabFirstShow => "tab_first_show",
            Self::Steady => "steady",
            Self::Resize => "resize",
            Self::Wheel => "wheel",
            Self::ThumbDrag => "thumb_drag",
            Self::Upsert => "upsert",
            Self::TableFull => "table_full",
            Self::Idle => "idle",
            Self::Transition => "transition",
            Self::Zoom80 => "zoom_80",
            Self::Zoom500 => "zoom_500",
            Self::Zoom2000 => "zoom_2000",
            Self::SnapshotReplace => "snapshot_replace",
            Self::CrosshairBurst => "crosshair_burst",
            Self::Pan => "pan",
            Self::PanMomentum => "pan_momentum",
            Self::Pinch => "pinch",
            Self::AxisDrag => "axis_drag",
            Self::BackfillLanding => "backfill_landing",
            Self::Replay1x => "replay_1x",
            Self::Replay16x => "replay_16x",
            Self::Replay64x => "replay_64x",
            Self::Replay1024x => "replay_1024x",
            Self::SkipQuiet => "skip_quiet",
            Self::SeekPreview => "seek_preview",
            Self::SeekLanding => "seek_landing",
        }
    }
}

/// The measurement tier (frame-budget §5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Offscreen through kui-perf-harness.
    T1,
    /// The fresh-process transition tier (RS-05).
    T1Cold,
    /// Headless GPU at 3024x1964.
    T2,
    /// Real windows (owner-run).
    T3,
}

/// A windowed (T3) scenario.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "script", rename_all = "snake_case")]
pub enum T3Script {
    /// RS-01, AT-01 and K-reproduce's 97.2 fps.
    LiveTicks,
    /// RS-01, AT-02 at `hz` pointer rate.
    Crosshair {
        /// Pointer injection rate.
        hz: u32,
    },
    /// RS-02, AT-03 with a 120 Hz crosshair.
    Replay {
        /// Playback speed multiplier.
        speed: u32,
    },
    /// RS-03, AT-12 and STATE-13.
    Spinner,
    /// RS-03, AT-10 static half.
    StaticIdle,
    /// RS-03, AT-10 inactive half (pulse and caret).
    InactivePulseCaret,
    /// RS-03, AT-11 soak and HOST-15.
    SparseFeedSoak {
        /// Feed rate.
        hz: u32,
    },
    /// RS-03 with the RS-01 chart, AT-11 trials.
    IdleToActive {
        /// Number of 10 s idle-then-move trials.
        trials: u32,
    },
    /// RS-04, AT-07.
    TabCycle,
    /// RS-06, AT-09.
    LiveResize,
    /// RS-07, AT-04.
    TableWheel,
    /// RS-07, AT-05.
    TableThumbDrag,
    /// RS-07, AT-06.
    TableUpserts,
    /// RS-08, AT-16.
    TwoWindows,
    /// B1, its nine zoom and load phases at 6 s each; no pointer.
    DenseLive,
    /// B2, AT-02 across six charts at `hz` pointer rate.
    ChartCrosshair {
        /// Pointer injection rate.
        hz: u32,
    },
    /// B2's gesture cycle at 120 Hz: pan, momentum, pinch, axis drag, backfill.
    ChartGestures,
    /// B3, AT-03: 30 s each at 1x, 16x, 64x and 1024x, then skip-quiet, under bursts.
    ReplayGroup,
    /// B4: 1 s and 5 s scrub drags at `hz`, each committed.
    ScrubSeek {
        /// Pointer injection rate.
        hz: u32,
    },
}

impl T3Script {
    /// Every T3 scenario, in catalogue order.
    pub const CATALOG: [Self; 25] = [
        Self::LiveTicks,
        Self::Crosshair { hz: 120 },
        Self::Crosshair { hz: 1000 },
        Self::Replay { speed: 1 },
        Self::Replay { speed: 4 },
        Self::Replay { speed: 16 },
        Self::Spinner,
        Self::StaticIdle,
        Self::InactivePulseCaret,
        Self::SparseFeedSoak { hz: 30 },
        Self::SparseFeedSoak { hz: 10 },
        Self::IdleToActive { trials: 50 },
        Self::TabCycle,
        Self::LiveResize,
        Self::TableWheel,
        Self::TableThumbDrag,
        Self::TableUpserts,
        Self::TwoWindows,
        Self::DenseLive,
        Self::ChartCrosshair { hz: 120 },
        Self::ChartCrosshair { hz: 1000 },
        Self::ChartGestures,
        Self::ReplayGroup,
        Self::ScrubSeek { hz: 120 },
        Self::ScrubSeek { hz: 1000 },
    ];

    /// The CLI label, e.g. `crosshair_1000` or `replay_16x`.
    pub fn label(self) -> String {
        match self {
            Self::LiveTicks => "live_ticks".to_owned(),
            Self::Crosshair { hz } => format!("crosshair_{hz}"),
            Self::Replay { speed } => format!("replay_{speed}x"),
            Self::Spinner => "spinner".to_owned(),
            Self::StaticIdle => "static_idle".to_owned(),
            Self::InactivePulseCaret => "inactive_pulse_caret".to_owned(),
            Self::SparseFeedSoak { hz } => format!("sparse_feed_{hz}hz"),
            Self::IdleToActive { trials } => format!("idle_to_active_{trials}"),
            Self::TabCycle => "tab_cycle".to_owned(),
            Self::LiveResize => "live_resize".to_owned(),
            Self::TableWheel => "table_wheel".to_owned(),
            Self::TableThumbDrag => "table_thumb_drag".to_owned(),
            Self::TableUpserts => "table_upserts".to_owned(),
            Self::TwoWindows => "two_windows".to_owned(),
            Self::DenseLive => "dense_live".to_owned(),
            Self::ChartCrosshair { hz } => format!("chart_crosshair_{hz}"),
            Self::ChartGestures => "chart_gestures".to_owned(),
            Self::ReplayGroup => "replay_group".to_owned(),
            Self::ScrubSeek { hz } => format!("scrub_seek_{hz}"),
        }
    }

    /// Parse a catalogued label.
    pub fn parse(text: &str) -> Option<Self> {
        Self::CATALOG
            .into_iter()
            .find(|script| script.label() == text)
    }

    /// The scene the script runs on.
    pub const fn scene(self) -> SceneId {
        match self {
            Self::LiveTicks | Self::Crosshair { .. } => SceneId::Rs01,
            Self::Replay { .. } => SceneId::Rs02,
            Self::Spinner
            | Self::StaticIdle
            | Self::InactivePulseCaret
            | Self::SparseFeedSoak { .. }
            | Self::IdleToActive { .. } => SceneId::Rs03,
            Self::TabCycle => SceneId::Rs04,
            Self::LiveResize => SceneId::Rs06,
            Self::TableWheel | Self::TableThumbDrag | Self::TableUpserts => SceneId::Rs07,
            Self::TwoWindows => SceneId::Rs08,
            Self::DenseLive => SceneId::B1DenseLive,
            Self::ChartCrosshair { .. } | Self::ChartGestures => SceneId::B2ChartManipulation,
            Self::ReplayGroup => SceneId::B3ReplayGroup,
            Self::ScrubSeek { .. } => SceneId::B4ScrubSeek,
        }
    }

    /// The frame population of the script's frames.
    pub const fn class(self) -> FramePopulation {
        match self {
            Self::LiveTicks | Self::TwoWindows | Self::DenseLive => FramePopulation::LiveTick,
            Self::Crosshair { .. } | Self::IdleToActive { .. } => FramePopulation::Crosshair,
            Self::Replay { .. } => FramePopulation::Replay,
            Self::Spinner
            | Self::StaticIdle
            | Self::InactivePulseCaret
            | Self::SparseFeedSoak { .. } => FramePopulation::Idle,
            Self::TabCycle => FramePopulation::TabSwitch,
            Self::LiveResize => FramePopulation::Resize,
            Self::TableWheel => FramePopulation::Wheel,
            Self::TableThumbDrag => FramePopulation::ThumbDrag,
            Self::TableUpserts => FramePopulation::Upsert,
            // A T3 report's class matches the T1 class of the same pointer rate.
            Self::ChartCrosshair { hz } => {
                if hz > 120 {
                    FramePopulation::CrosshairBurst
                } else {
                    FramePopulation::Crosshair
                }
            }
            Self::ChartGestures => FramePopulation::Pan,
            Self::ReplayGroup => FramePopulation::Replay,
            Self::ScrubSeek { .. } => FramePopulation::SeekPreview,
        }
    }

    /// The spec duration (frame-budget §6).
    pub const fn default_duration(self) -> Duration {
        match self {
            Self::LiveTicks
            | Self::Crosshair { .. }
            | Self::Replay { .. }
            | Self::StaticIdle
            | Self::TwoWindows
            | Self::DenseLive
            | Self::ChartCrosshair { .. }
            | Self::ChartGestures
            | Self::ScrubSeek { .. } => Duration::from_mins(1),
            Self::Spinner | Self::LiveResize | Self::TableWheel => Duration::from_secs(10),
            Self::InactivePulseCaret => Duration::from_secs(30),
            Self::SparseFeedSoak { .. } => Duration::from_hours(1),
            Self::IdleToActive { trials } => Duration::from_secs(10 * trials as u64 + 5),
            Self::TabCycle => Duration::from_secs(40),
            Self::TableThumbDrag => Duration::from_secs(5),
            Self::TableUpserts => Duration::from_secs(20),
            Self::ReplayGroup => Duration::from_secs(150),
        }
    }
}

/// An RS-05 cold transition, one fresh process each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColdTransition {
    /// `UnifiedRenderer::new` on a fresh device (302-433 ms cold).
    ColdPipelines,
    /// First Charts show: first frame, about 24 ms CPU.
    FirstChartsShow,
    /// First bold and italic: font match 5-9 ms, first bold layout 9.0-16.2 ms.
    FirstBoldItalic,
    /// First modal with 32 icons: 6.0-6.2 ms.
    FirstIconModal,
    /// Symbol switch to a CJK symbol with about 300 new strings: 5.8-6.2 ms.
    CjkSymbolSwitch,
    /// DPI 2 to 1: 5.5 ms.
    Dpi2To1,
    /// Atlas growth 1024 to 2048 to 4096.
    AtlasGrowth,
}

impl ColdTransition {
    /// All transitions.
    pub const ALL: [Self; 7] = [
        Self::ColdPipelines,
        Self::FirstChartsShow,
        Self::FirstBoldItalic,
        Self::FirstIconModal,
        Self::CjkSymbolSwitch,
        Self::Dpi2To1,
        Self::AtlasGrowth,
    ];

    /// The snake_case name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ColdPipelines => "cold_pipelines",
            Self::FirstChartsShow => "first_charts_show",
            Self::FirstBoldItalic => "first_bold_italic",
            Self::FirstIconModal => "first_icon_modal",
            Self::CjkSymbolSwitch => "cjk_symbol_switch",
            Self::Dpi2To1 => "dpi_2_to_1",
            Self::AtlasGrowth => "atlas_growth",
        }
    }

    /// Parse a name.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|transition| transition.name() == text)
    }
}

/// How a scene instance is driven.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneConfig {
    /// The tier driving the scene.
    pub tier: Tier,
    /// The windowed scenario, for T3.
    pub script: Option<T3Script>,
    /// Replica weights.
    pub weights: ReplicaWeights,
}

impl SceneConfig {
    /// A T1 scene.
    pub const fn t1(weights: ReplicaWeights) -> Self {
        Self {
            tier: Tier::T1,
            script: None,
            weights,
        }
    }

    /// A T2 scene.
    pub const fn t2(weights: ReplicaWeights) -> Self {
        Self {
            tier: Tier::T2,
            script: None,
            weights,
        }
    }

    /// A T3 scene for `script`.
    pub const fn t3(script: T3Script, weights: ReplicaWeights) -> Self {
        Self {
            tier: Tier::T3,
            script: Some(script),
            weights,
        }
    }
}

/// Real-time stimulus of the windowed tier, stepped on its own thread.
///
/// The offscreen tiers call the same state changes from `Scene::tick` with
/// virtual time, so T1 and T3 drive identical workloads.
pub trait LiveStimulus: Send + Sync {
    /// How often the runner steps the stimulus.
    fn period(&self) -> std::time::Duration;
    /// Apply every change due by `elapsed` since the run started.
    fn step(&self, elapsed: std::time::Duration);
}

/// A kui-perf-harness scene extended for the three canary tiers.
pub trait CanaryScene: Scene {
    /// Which RS this is.
    fn id(&self) -> SceneId;
    /// How it is driven.
    fn config(&self) -> &SceneConfig;
    /// Frames of the configured offscreen tier (T1 or T2).
    fn frames(&self) -> u64;
    /// The class of offscreen `frame` (T3: the script's class).
    fn frame_class(&self, frame: u64) -> FramePopulation;
    /// Harness-side readings recorded during the run.
    fn readings(&self) -> ReplicaReadings;
    /// The windowed scripts this scene serves.
    fn t3_scripts(&self) -> &'static [T3Script];
    /// The window's latency profile (client-app's main window is `LowLatency`).
    fn latency_profile(&self) -> LatencyProfile {
        LatencyProfile::LowLatency
    }
    /// Real-time stimuli for T3.
    fn live_stimuli(&self) -> Vec<Arc<dyn LiveStimulus>> {
        Vec::new()
    }
    /// Logical region pointer scripts sweep, recorded in `after_warmup`.
    fn pointer_region(&self) -> Option<Rect> {
        None
    }
    /// Logical track a drag script uses (RS-07's scrollbar, B4's scrub
    /// track), recorded in `after_warmup`.
    fn drag_track(&self) -> Option<Rect> {
        None
    }
    /// Logical bounds of the chart gesture scripts target, recorded in `after_warmup`.
    fn gesture_target(&self) -> Option<Rect> {
        None
    }
    /// `kui_frame::timings::stamp_ns` of every feed publish (HOST-15 park detection).
    fn feed_publish_stamps(&self) -> Vec<u64> {
        Vec::new()
    }
    /// The other window of a two-window scene.
    fn companion(&self) -> Option<Arc<dyn CanaryScene>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_ids_parse_from_codes_shorts_and_names() {
        for id in SceneId::ALL {
            assert_eq!(SceneId::parse(id.code()), Some(id));
            assert_eq!(SceneId::parse(id.short()), Some(id));
            assert_eq!(SceneId::parse(id.name()), Some(id));
        }
        assert_eq!(SceneId::parse("rs09"), None);
    }

    #[test]
    fn every_catalogued_script_round_trips_and_targets_a_frame_loop_scene() {
        for script in T3Script::CATALOG {
            assert_eq!(T3Script::parse(&script.label()), Some(script));
            assert_ne!(
                script.scene(),
                SceneId::Rs05,
                "RS-05 is the fresh-process tier"
            );
            assert!(script.default_duration() > Duration::ZERO);
        }
    }

    #[test]
    fn cold_transitions_parse_from_their_names() {
        for transition in ColdTransition::ALL {
            assert_eq!(ColdTransition::parse(transition.name()), Some(transition));
        }
    }

    #[test]
    fn offscreen_virtual_time_advances_one_60hz_frame_per_frame() {
        assert_eq!(frame_elapsed(0), Duration::from_micros(16_667));
        assert_eq!(frame_elapsed(59), Duration::from_micros(1_000_020));
    }

    /// A report names a population as its snake_case name, whatever the
    /// Rust type is called.
    #[test]
    fn a_population_serializes_as_its_name() {
        for population in [
            FramePopulation::FirstFrame,
            FramePopulation::LiveTick,
            FramePopulation::Crosshair,
            FramePopulation::FullDamage,
            FramePopulation::TabFollowUp,
            FramePopulation::Zoom500,
        ] {
            let json = serde_json::to_value(population).expect("serialize");
            assert_eq!(json, population.name());
        }
        assert_eq!(
            serde_json::to_value(FramePopulation::LiveTick).expect("serialize"),
            "live_tick"
        );
    }

    #[test]
    fn scripts_serialize_with_their_parameters() {
        let json = serde_json::to_value(T3Script::Crosshair { hz: 1000 }).expect("serialize");
        assert_eq!(json["script"], "crosshair");
        assert_eq!(json["hz"], 1000);
    }

    #[test]
    fn b1_has_its_workload_name_and_code() {
        assert_eq!(SceneId::parse("B1"), Some(SceneId::B1DenseLive));
        assert_eq!(SceneId::parse("tui_dense_live"), Some(SceneId::B1DenseLive));
        assert_eq!(SceneId::B1DenseLive.short(), "b1");
        assert_eq!(
            serde_json::to_value(SceneId::B1DenseLive).expect("serialize"),
            "b1_dense_live"
        );
    }

    #[test]
    fn b1_classes_and_script_are_named() {
        for (class, name) in [
            (FramePopulation::Zoom80, "zoom_80"),
            (FramePopulation::Zoom500, "zoom_500"),
            (FramePopulation::Zoom2000, "zoom_2000"),
            (FramePopulation::SnapshotReplace, "snapshot_replace"),
        ] {
            assert_eq!(class.name(), name);
            assert_eq!(serde_json::to_value(class).expect("serialize"), name);
        }
        let script = T3Script::DenseLive;
        assert_eq!(T3Script::parse("dense_live"), Some(script));
        assert_eq!(script.scene(), SceneId::B1DenseLive);
        assert_eq!(script.class(), FramePopulation::LiveTick);
        assert_eq!(script.default_duration(), Duration::from_mins(1));
    }

    #[test]
    fn b2_to_b4_have_their_workload_names_and_codes() {
        for (id, code, short, name, tag) in [
            (
                SceneId::B2ChartManipulation,
                "B2",
                "b2",
                "tui_chart_manipulation",
                "b2_chart_manipulation",
            ),
            (
                SceneId::B3ReplayGroup,
                "B3",
                "b3",
                "tui_replay_group",
                "b3_replay_group",
            ),
            (
                SceneId::B4ScrubSeek,
                "B4",
                "b4",
                "tui_scrub_seek",
                "b4_scrub_seek",
            ),
        ] {
            assert_eq!(SceneId::parse(code), Some(id));
            assert_eq!(SceneId::parse(name), Some(id));
            assert_eq!(id.code(), code);
            assert_eq!(id.short(), short);
            assert_eq!(id.name(), name);
            assert_eq!(serde_json::to_value(id).expect("serialize"), tag);
        }
    }

    #[test]
    fn b2_to_b4_classes_are_named() {
        for (class, name) in [
            (FramePopulation::CrosshairBurst, "crosshair_burst"),
            (FramePopulation::Pan, "pan"),
            (FramePopulation::PanMomentum, "pan_momentum"),
            (FramePopulation::Pinch, "pinch"),
            (FramePopulation::AxisDrag, "axis_drag"),
            (FramePopulation::BackfillLanding, "backfill_landing"),
            (FramePopulation::Replay1x, "replay_1x"),
            (FramePopulation::Replay16x, "replay_16x"),
            (FramePopulation::Replay64x, "replay_64x"),
            (FramePopulation::Replay1024x, "replay_1024x"),
            (FramePopulation::SkipQuiet, "skip_quiet"),
            (FramePopulation::SeekPreview, "seek_preview"),
            (FramePopulation::SeekLanding, "seek_landing"),
        ] {
            assert_eq!(class.name(), name);
            assert_eq!(serde_json::to_value(class).expect("serialize"), name);
        }
    }

    #[test]
    fn b2_to_b4_scripts_target_their_scenes() {
        for (script, label, scene, class, seconds) in [
            (
                T3Script::ChartCrosshair { hz: 120 },
                "chart_crosshair_120",
                SceneId::B2ChartManipulation,
                FramePopulation::Crosshair,
                60,
            ),
            (
                T3Script::ChartCrosshair { hz: 1000 },
                "chart_crosshair_1000",
                SceneId::B2ChartManipulation,
                FramePopulation::CrosshairBurst,
                60,
            ),
            (
                T3Script::ChartGestures,
                "chart_gestures",
                SceneId::B2ChartManipulation,
                FramePopulation::Pan,
                60,
            ),
            (
                T3Script::ReplayGroup,
                "replay_group",
                SceneId::B3ReplayGroup,
                FramePopulation::Replay,
                150,
            ),
            (
                T3Script::ScrubSeek { hz: 120 },
                "scrub_seek_120",
                SceneId::B4ScrubSeek,
                FramePopulation::SeekPreview,
                60,
            ),
            (
                T3Script::ScrubSeek { hz: 1000 },
                "scrub_seek_1000",
                SceneId::B4ScrubSeek,
                FramePopulation::SeekPreview,
                60,
            ),
        ] {
            assert_eq!(script.label(), label);
            assert_eq!(T3Script::parse(label), Some(script));
            assert_eq!(script.scene(), scene);
            assert_eq!(script.class(), class);
            assert_eq!(script.default_duration(), Duration::from_secs(seconds));
        }
    }
}
