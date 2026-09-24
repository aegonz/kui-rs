//! Calibratable sizes of the replica scenes (K-replica).

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

const CALIBRATED_JSON: &str = include_str!("../calibration/replica-weights.json");

/// Sizes that set each replica's weight against client-app@`7a1aa154`.
///
/// Calibration (`docs/perf/v2-canary-calibration.md`) edits
/// `calibration/replica-weights.json`; every tier embeds it, and every report
/// records the weights that produced it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicaWeights {
    /// Watchlist rows in the chrome (drives the element count).
    pub chrome_watchlist_rows: usize,
    /// Order-book rows in the chrome.
    pub chrome_book_rows: usize,
    /// Candles the replica chart paints.
    pub visible_candles: usize,
    /// Candles in the ChartModel-sized value cloned on every paint (MR-21).
    pub model_candles: usize,
    /// Indicator series in that value.
    pub model_indicator_series: usize,
    /// Points per indicator series.
    pub model_indicator_len: usize,
    /// Heap strings in that value (one allocation each per clone).
    pub model_labels: usize,
    /// Bytes per string.
    pub model_label_bytes: usize,
    /// Grid lines and axis labels per chart section.
    pub grid_lines: usize,
    /// Wrapping news paragraphs in RS-06.
    pub news_paragraphs: usize,
    /// RS-07 table rows.
    pub table_rows: u64,
    /// New strings per RS-08 transition and per RS-05 CJK switch.
    pub transition_strings: usize,
    /// Busy time that tops an RS-08 transition up to about 6 ms.
    pub transition_spin_us: u64,
}

impl Default for ReplicaWeights {
    fn default() -> Self {
        Self {
            chrome_watchlist_rows: 60,
            chrome_book_rows: 24,
            visible_candles: 240,
            model_candles: 20_150,
            model_indicator_series: 8,
            model_indicator_len: 2_500,
            model_labels: 603,
            model_label_bytes: 32,
            grid_lines: 12,
            news_paragraphs: 12,
            table_rows: 100_000,
            transition_strings: 300,
            transition_spin_us: 3_000,
        }
    }
}

impl ReplicaWeights {
    /// The weights committed in `calibration/replica-weights.json`.
    pub fn calibrated() -> Self {
        Self::from_json(CALIBRATED_JSON).expect("calibration/replica-weights.json is valid")
    }

    /// Parse and validate a weights document.
    pub fn from_json(text: &str) -> Result<Self> {
        let weights: Self = serde_json::from_str(text)?;
        weights.validate()?;
        Ok(weights)
    }

    /// Every weight is positive.
    pub fn validate(&self) -> Result<()> {
        let sizes = [
            self.chrome_watchlist_rows,
            self.chrome_book_rows,
            self.visible_candles,
            self.model_candles,
            self.model_indicator_series,
            self.model_indicator_len,
            self.model_labels,
            self.model_label_bytes,
            self.grid_lines,
            self.news_paragraphs,
            self.transition_strings,
        ];
        ensure!(
            sizes.iter().all(|size| *size > 0)
                && self.table_rows > 0
                && self.transition_spin_us > 0,
            "every replica weight must be positive: {self:?}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_weights_parse_and_are_positive() {
        let weights = ReplicaWeights::calibrated();
        assert!(weights.validate().is_ok());
    }

    #[test]
    fn a_zero_weight_is_rejected() {
        let mut json = serde_json::to_value(ReplicaWeights::default()).expect("serialize");
        json["table_rows"] = 0.into();
        assert!(ReplicaWeights::from_json(&json.to_string()).is_err());
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let mut json = serde_json::to_value(ReplicaWeights::default()).expect("serialize");
        json["surprise"] = 1.into();
        assert!(ReplicaWeights::from_json(&json.to_string()).is_err());
    }
}
