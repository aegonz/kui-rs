//! The charts' workloads (`kui-render-bench ab`'s `chart/`).
//!
//! - `chart/ticks_money_12`: a value axis's 12-interval ticks and their
//!   money labels, cut into the parts the numeric table draws, in en-US,
//!   de-DE and fr-FR, with no window.
//! - `chart/bars_96_data` and `chart/bars_1000_data`: one amount of a
//!   stacked bar chart of 12 × 8 and 125 × 8 rises by $500 and falls back,
//!   inside the same ticks; only the plot repaints.
//! - `chart/resize_drag`: a 12 × 8 bar chart's window widens 4 points a
//!   frame, 400 points and back, as a live drag does.
//! - `chart/scheme_switch`: four 12 × 8 charts under a scheme that flips
//!   one way and back; no chart node runs.
//! - `chart/locale_switch`: four 12 × 8 charts under a locale that flips
//!   between en-US and de-DE; each axis repaints.
//!
//! The frames are `kui_chart::ab`'s, as the `table/` workloads' are
//! kui-table's (base's copy of this file is built against head's crates),
//! and each asserts what its frame ran: a frame that did less stops the run
//! instead of reading as faster.

use std::hint::black_box;
use std::sync::Arc;

use kui_chart::ab::{ChartLoad, Shape, TicksMoney};
use kui_theme_rubber::DARK_TITANIUM;
use kui_widgets::theme::{Scheme, Srgb, Token};

use super::cells::measure;
use super::compare::WorkloadRun;

/// Ticks and money labels in three locales.
const TICKS_MONEY: &str = "chart/ticks_money_12";
/// A $500 change to one bar of a 12 × 8 bar chart, and back.
const BARS_96: &str = "chart/bars_96_data";
/// A $500 change to one bar of a 125 × 8 bar chart, and back.
const BARS_1000: &str = "chart/bars_1000_data";
/// A live drag's resize of a 12 × 8 bar chart.
const RESIZE: &str = "chart/resize_drag";
/// A scheme switch under four charts.
const SCHEME: &str = "chart/scheme_switch";
/// A locale switch under four charts.
const LOCALE: &str = "chart/locale_switch";

/// The workloads, in report order: a slice, as [`super::cells::NAMES`]
/// explains.
pub const NAMES: &[&str] = &[TICKS_MONEY, BARS_96, BARS_1000, RESIZE, SCHEME, LOCALE];

/// The scheme the switch flips to: Soft Rubber's dark scheme with another
/// background and a lighter gridline.
const NIGHT: Scheme = DARK_TITANIUM
    .derive("chart night")
    .with(Token::Bg, Srgb::hex(0x20_24_2a))
    .with(Token::ChartGrid, Srgb::white(0.08));

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    if name == TICKS_MONEY {
        let mut load = TicksMoney::new();
        return measure(name, advisory, |_| {
            black_box(load.step());
        });
    }
    let theme = &kui_theme_rubber::THEME;
    let fonts = Arc::new(kui_text::testing::plex_sans());
    match name {
        BARS_96 | BARS_1000 => {
            let cats = if name == BARS_96 { 12 } else { 125 };
            let mut load = ChartLoad::new(theme, fonts, Shape::bars(cats, 8), None);
            measure(name, advisory, |_| {
                black_box(load.data_step());
            })
        }
        RESIZE => {
            let mut load = ChartLoad::new(theme, fonts, Shape::bars(12, 8), None);
            measure(name, advisory, |_| {
                black_box(load.resize_step());
            })
        }
        SCHEME => {
            let mut load = ChartLoad::new(theme, fonts, Shape::board(4), Some(NIGHT));
            measure(name, advisory, |_| {
                black_box(load.scheme_step());
            })
        }
        LOCALE => {
            let mut load = ChartLoad::new(theme, fonts, Shape::board(4), None);
            measure(name, advisory, |_| {
                black_box(load.locale_step());
            })
        }
        _ => panic!("no chart workload is named {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::NAMES;

    /// Every chart workload is a `chart/` row, listed once (kui-chart's own
    /// tests run each frame's asserts).
    #[test]
    fn every_chart_row_is_listed_once() {
        for name in NAMES {
            assert!(name.starts_with("chart/"), "{name}");
            assert_eq!(NAMES.iter().filter(|n| *n == name).count(), 1, "{name}");
        }
    }
}
