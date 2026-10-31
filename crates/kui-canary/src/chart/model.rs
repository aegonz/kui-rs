//! `ChartModelReplica`: a value sized like client-app's `ChartModel` (MR-21).

use crate::weights::ReplicaWeights;

/// Seconds per bar.
pub const BAR_SECONDS: i64 = 60;
/// Time of the first synthetic bar: a 09:30 session open.
pub const START_TIME_S: i64 = 1_758_634_200;

/// One OHLCV bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candle {
    /// Bar open time, seconds since the Unix epoch.
    pub time_s: i64,
    /// Open.
    pub open: f64,
    /// High.
    pub high: f64,
    /// Low.
    pub low: f64,
    /// Close.
    pub close: f64,
    /// Volume.
    pub volume: f64,
}

/// The replica chart's model: candles, indicator series and labels.
///
/// client-app clones its `ChartModel` on every live paint (`self.model.peek()`
/// in `ChartElement::render`), about 614 allocations and 1.16 MB per Charts
/// frame (GA2). The replica holds a value of that shape and size and clones it
/// on every paint until V6, so v2 is never measured lighter than the app.
#[derive(Clone, Debug, PartialEq)]
pub struct ChartModelReplica {
    /// Bars, oldest first; the last one is forming.
    pub candles: Vec<Candle>,
    /// Indicator series.
    pub indicators: Vec<Vec<f64>>,
    /// Heap strings standing in for the model's text payload.
    pub labels: Vec<String>,
    /// Last traded price.
    pub last_price: f64,
    /// Sequence of the last live tick.
    pub tick_seq: u64,
    /// Sequence of the last mock upsert (a closed bar).
    pub mock_seq: u64,
    /// Replay playhead offset in whole pixels (RS-02).
    pub scroll_px: u32,
}

impl ChartModelReplica {
    /// A model sized by `weights`.
    pub fn synthetic(weights: &ReplicaWeights) -> Self {
        let candles: Vec<Candle> = (0..weights.model_candles).map(synthetic_candle).collect();
        let indicators = (0..weights.model_indicator_series)
            .map(|series| {
                (0..weights.model_indicator_len)
                    .map(|index| 737.0 + ((index + series * 37) as f64 * 0.01).sin() * 5.0)
                    .collect()
            })
            .collect();
        let labels = (0..weights.model_labels)
            .map(|index| label(index, weights.model_label_bytes))
            .collect();
        let last_price = candles.last().map_or(737.0, |candle| candle.close);
        Self {
            candles,
            indicators,
            labels,
            last_price,
            tick_seq: 0,
            mock_seq: 0,
            scroll_px: 0,
        }
    }

    /// A live trade folded into the forming bar.
    pub fn apply_tick(&mut self, seq: u64) {
        let price = 737.0 + (seq as f64 * 0.37).sin() * 1.2;
        if let Some(forming) = self.candles.last_mut() {
            forming.close = price;
            forming.high = forming.high.max(price);
            forming.low = forming.low.min(price);
            forming.volume += 1.0;
        }
        self.last_price = price;
        self.tick_seq = seq;
    }

    /// The mock source closes a bar: the window rolls forward one bar.
    pub fn apply_mock_upsert(&mut self, seq: u64) {
        let next_time = self
            .candles
            .last()
            .map_or(START_TIME_S, |candle| candle.time_s + BAR_SECONDS);
        let open = self.last_price;
        let drift = (seq as f64 * 0.9).sin() * 0.8;
        let candle = Candle {
            time_s: next_time,
            open,
            high: open.max(open + drift) + 0.15,
            low: open.min(open + drift) - 0.15,
            close: open + drift,
            volume: 1_000.0,
        };
        if !self.candles.is_empty() {
            self.candles.remove(0);
        }
        self.candles.push(candle);
        self.last_price = candle.close;
        self.mock_seq = seq;
    }

    /// A 500-bar `NativeSnapshot` replacement: the newest `page.len()` bars
    /// take the page's prices and volumes and keep their times.
    pub fn replace_tail(&mut self, page: &[Candle]) {
        let start = self.candles.len().saturating_sub(page.len());
        for (slot, bar) in self.candles[start..].iter_mut().zip(page) {
            *slot = Candle {
                time_s: slot.time_s,
                ..*bar
            };
        }
        if let Some(last) = self.candles.last() {
            self.last_price = last.close;
        }
    }

    /// A backfill page: `page`'s bars go in front of bar `at` (the oldest
    /// resident bar), timed to end one bar before it.
    pub fn prepend(&mut self, at: usize, page: &[Candle]) {
        let at = at.min(self.candles.len());
        let first = self.candles.get(at).map_or(START_TIME_S, |bar| bar.time_s);
        let count = page.len() as i64;
        let timed = page.iter().enumerate().map(|(index, bar)| Candle {
            time_s: first - (count - index as i64) * BAR_SECONDS,
            ..*bar
        });
        self.candles.splice(at..at, timed);
    }

    /// Playback closed `count` bars of `bar_seconds` each: the oldest `count`
    /// bars leave and new ones walk on from the last close, so the length
    /// stays. `count` is capped at the length.
    pub fn append_bars(&mut self, count: usize, bar_seconds: i64) {
        let count = count.min(self.candles.len());
        if count == 0 {
            return;
        }
        // Read before the drain: when every bar leaves, the walk still
        // starts from the last close.
        let mut previous = self.candles[self.candles.len() - 1];
        self.candles.drain(..count);
        for _ in 0..count {
            self.mock_seq += 1;
            let open = previous.close;
            let close = open + (self.mock_seq as f64 * 0.9).sin() * 0.8;
            // High and low at least 0.4 from the close, as a synthetic bar's
            // are, so the dense chart's outputs stay inside its price pane.
            let bar = Candle {
                time_s: previous.time_s + bar_seconds,
                open,
                high: open.max(close) + 0.4,
                low: open.min(close) - 0.4,
                close,
                volume: 1_000.0,
            };
            self.candles.push(bar);
            previous = bar;
        }
        self.last_price = previous.close;
    }

    /// A seek: the newest `bars.len()` bars become `bars`, times included;
    /// the length stays.
    pub fn rewrite_window(&mut self, bars: &[Candle]) {
        let keep = bars.len().min(self.candles.len());
        let start = self.candles.len() - keep;
        self.candles[start..].copy_from_slice(&bars[bars.len() - keep..]);
        if let Some(last) = self.candles.last() {
            self.last_price = last.close;
        }
    }

    /// The newest `count` bars.
    pub fn visible(&self, count: usize) -> &[Candle] {
        let start = self.candles.len().saturating_sub(count);
        &self.candles[start..]
    }

    /// Heap allocations one clone performs.
    pub fn heap_allocations(&self) -> usize {
        let outer = usize::from(!self.candles.is_empty())
            + usize::from(!self.indicators.is_empty())
            + usize::from(!self.labels.is_empty());
        outer
            + self
                .indicators
                .iter()
                .filter(|series| !series.is_empty())
                .count()
            + self.labels.iter().filter(|text| !text.is_empty()).count()
    }

    /// Heap bytes one clone copies.
    pub fn heap_bytes(&self) -> usize {
        self.candles.len() * size_of::<Candle>()
            + self.indicators.len() * size_of::<Vec<f64>>()
            + self
                .indicators
                .iter()
                .map(|series| series.len() * size_of::<f64>())
                .sum::<usize>()
            + self.labels.len() * size_of::<String>()
            + self.labels.iter().map(String::len).sum::<usize>()
    }
}

/// Deterministic bar `index` of the synthetic series.
pub fn synthetic_candle(index: usize) -> Candle {
    let phase = index as f64 * 0.05;
    let open = 737.0 + phase.sin() * 3.0;
    let close = 737.0 + (phase + 0.04).sin() * 3.0;
    Candle {
        time_s: START_TIME_S + index as i64 * BAR_SECONDS,
        open,
        high: open.max(close) + 0.4 + (phase * 3.0).cos().abs() * 0.3,
        low: open.min(close) - 0.4 - (phase * 2.0).sin().abs() * 0.3,
        close,
        volume: 1_000.0 + (index % 97) as f64 * 11.0,
    }
}

fn label(index: usize, bytes: usize) -> String {
    let mut text = format!("{index:0>bytes$}");
    text.truncate(bytes);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_model_has_client_app_chart_model_weight() {
        let model = ChartModelReplica::synthetic(&ReplicaWeights::default());
        assert_eq!(
            model.heap_allocations(),
            614,
            "GA2: about 614 allocations per clone"
        );
        let bytes = model.heap_bytes();
        assert!(
            (1_150_000..=1_200_000).contains(&bytes),
            "GA2: about 1.16 MB per clone, got {bytes}"
        );
    }

    #[test]
    fn a_tick_updates_the_forming_candle_and_last_price() {
        let mut model = ChartModelReplica::synthetic(&ReplicaWeights::default());
        let before = *model.candles.last().expect("candles");
        model.apply_tick(7);
        let after = *model.candles.last().expect("candles");
        assert_eq!(after.time_s, before.time_s);
        assert_eq!(after.close, model.last_price);
        assert_eq!(model.tick_seq, 7);
    }

    #[test]
    fn a_mock_upsert_rolls_the_window_forward_at_constant_size() {
        let mut model = ChartModelReplica::synthetic(&ReplicaWeights::default());
        let len = model.candles.len();
        let first_visible = model.visible(240)[0].time_s;
        model.apply_mock_upsert(1);
        assert_eq!(model.candles.len(), len);
        assert_eq!(model.visible(240)[0].time_s, first_visible + BAR_SECONDS);
        assert_eq!(model.mock_seq, 1);
    }

    #[test]
    fn visible_returns_the_newest_candles() {
        let model = ChartModelReplica::synthetic(&ReplicaWeights::default());
        let visible = model.visible(240);
        assert_eq!(visible.len(), 240);
        assert_eq!(visible.last(), model.candles.last());
    }

    #[test]
    fn a_tail_replacement_keeps_times_and_older_bars() {
        let mut model = ChartModelReplica::synthetic(&ReplicaWeights::default());
        let len = model.candles.len();
        let older = model.candles[len - 4];
        let page: Vec<Candle> = (0..3).map(|index| synthetic_candle(index + 7)).collect();
        let times: Vec<i64> = model.candles[len - 3..]
            .iter()
            .map(|bar| bar.time_s)
            .collect();
        model.replace_tail(&page);
        assert_eq!(model.candles[len - 4], older);
        for (offset, bar) in model.candles[len - 3..].iter().enumerate() {
            assert_eq!(bar.time_s, times[offset]);
            assert_eq!(bar.close, page[offset].close);
        }
        assert_eq!(model.last_price, page[2].close);
    }

    #[test]
    fn a_backfill_page_goes_in_front_of_the_oldest_resident_bar() {
        let mut model = ChartModelReplica::synthetic(&ReplicaWeights::default());
        let len = model.candles.len();
        let at = len - 4_000;
        let oldest = model.candles[at];
        let page: Vec<Candle> = (0..500).map(synthetic_candle).collect();
        model.prepend(at, &page);
        assert_eq!(model.candles.len(), len + 500);
        assert_eq!(model.candles[at + 500], oldest);
        assert_eq!(model.candles[at + 499].time_s, oldest.time_s - BAR_SECONDS);
        assert_eq!(model.candles[at].time_s, oldest.time_s - 500 * BAR_SECONDS);
        assert_eq!(model.candles[at].close, page[0].close);
    }

    #[test]
    fn playback_rolls_the_window_forward_without_growing_it() {
        let mut model = ChartModelReplica::synthetic(&ReplicaWeights::default());
        let len = model.candles.len();
        let last = model.candles[len - 1];
        model.append_bars(3, 1);
        assert_eq!(model.candles.len(), len);
        assert_eq!(model.candles[len - 3].time_s, last.time_s + 1);
        assert_eq!(model.candles[len - 1].time_s, last.time_s + 3);
        assert_eq!(model.candles[len - 3].open, last.close);
        assert_eq!(model.last_price, model.candles[len - 1].close);
        let last = model.candles[len - 1];
        model.append_bars(len * 2, 60);
        assert_eq!(model.candles.len(), len, "capped at the model's length");
        assert_eq!(
            (model.candles[0].time_s, model.candles[0].open),
            (last.time_s + 60, last.close),
            "every bar left, and the new ones walk on from the last close"
        );
        for bar in &model.candles {
            assert!(
                bar.high - bar.close >= 0.4 - 1e-9 && bar.close - bar.low >= 0.4 - 1e-9,
                "an appended bar's high and low are at least 0.4 from its close: {bar:?}"
            );
        }
    }

    #[test]
    fn a_seek_rewrites_the_newest_bars_in_place() {
        let mut model = ChartModelReplica::synthetic(&ReplicaWeights::default());
        let len = model.candles.len();
        let older = model.candles[len - 2_001];
        let window: Vec<Candle> = (0..2_000)
            .map(|index| synthetic_candle(index + 50_000))
            .collect();
        model.rewrite_window(&window);
        assert_eq!(model.candles.len(), len);
        assert_eq!(&model.candles[len - 2_000..], window.as_slice());
        assert_eq!(model.candles[len - 2_001], older);
        assert_eq!(model.last_price, window[1_999].close);
    }
}
