//! A run's startup timeline and cold-path compile counts (KUI v2 PW1).

use serde::{Deserialize, Serialize};

use crate::error::SchemaError;

/// One startup stage's first occurrence in the process.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupStamp {
    /// kui's `StartupStage::name` (`process_start`, `graphics_ready`,
    /// `window_created`, `first_publish`, `first_present`, and later
    /// stages as kui adds them).
    pub stage: String,
    /// Nanoseconds from the timeline's origin, normally `process_start`.
    pub since_start_ns: u64,
}

/// The process startup timeline of a windowed run. A list, so a stage kui
/// adds later needs no schema change; readers look stages up by name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupTimeline {
    /// The stamped stages, in kui's declaration order.
    pub stamps: Vec<StartupStamp>,
}

impl StartupTimeline {
    /// `stage`'s time since the origin, if it was stamped.
    #[must_use]
    pub fn stamp(&self, stage: &str) -> Option<u64> {
        self.stamps
            .iter()
            .find(|stamp| stamp.stage == stage)
            .map(|stamp| stamp.since_start_ns)
    }

    /// Every stage name is non-blank and appears once.
    pub fn validate(&self, document: &'static str) -> Result<(), SchemaError> {
        for (index, stamp) in self.stamps.iter().enumerate() {
            if stamp.stage.trim().is_empty() {
                return Err(SchemaError::invalid(
                    document,
                    "startup.stamps",
                    format!("stamp {index} has a blank stage name"),
                ));
            }
            if self.stamps[..index]
                .iter()
                .any(|earlier| earlier.stage == stamp.stage)
            {
                return Err(SchemaError::invalid(
                    document,
                    "startup.stamps",
                    format!("stage {} is stamped twice", stamp.stage),
                ));
            }
        }
        Ok(())
    }
}

/// Shader compiles and font-match scans, by thread class.
///
/// The whole process's totals when the report was written (kui's
/// `PipelineCompiles` and `FontMatchScans`). A frame-path thread is a
/// window's UI or render thread; a worker is any other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompileCounts {
    /// Shader modules and pipelines compiled on a frame-path thread.
    pub pipeline_compiles_frame_path: u64,
    /// Shader modules and pipelines compiled on a worker.
    pub pipeline_compiles_worker: u64,
    /// Font-match scans on a UI thread.
    pub font_match_scans_ui_thread: u64,
    /// Font-match scans on a render thread.
    pub font_match_scans_render_thread: u64,
    /// Font-match scans on a worker.
    pub font_match_scans_worker: u64,
}
