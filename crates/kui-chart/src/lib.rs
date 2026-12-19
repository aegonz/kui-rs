//! Business charts for KUI apps: the exact pieces a chart is drawn from.
//!
//! - **Data** lives in the app's state, never in a frame: [`Cats`] holds
//!   categories × stacks of exact amounts at one scale (months by region,
//!   products by quarter), [`Slices`] the parts of one whole. Each
//!   reserves its capacity once and copies into it, so a change that fits
//!   allocates nothing, and a write of equal contents reports no change, so
//!   `Local::edit_if` marks no reader.
//! - **Series** ([`series`]) hold x/y points in `f64`, dates as days or
//!   seconds, a missing value as NaN. A plot's [`series::Window`] thins
//!   them for the screen (each bucket's lowest and highest, at most 1/16
//!   of a device px wide and inside the shader's column limit, with a
//!   min/max tree from 4,096 points) and keeps them until the data or the
//!   view moves past its margin.
//! - **Value ticks** ([`ticks::nice`]) are exact: a step of 1, 2, 2.5 or 5
//!   × 10^k in the data's own units, found and snapped on integers (no
//!   float on the way), never more than 13 ticks.
//! - **Date ticks** ([`ticks::dates`]) are civil dates on a fixed ladder
//!   (days, weeks from the locale's first weekday, the 1st of months,
//!   quarters, halves, years), chosen so their labels never overlap and
//!   never more than [`ticks::MAX_TICKS`] of them.
//! - **Labels** ([`labels`]) write a tick as the locale writes numbers,
//!   money, percentages and dates, into stack buffers: every tick of an axis
//!   at the same decimals, and money at the currency's minor digits unless
//!   every tick is whole.
//!
//! - **Charts** draw them: [`BarChart`] (categories × stacks as bars over a
//!   value axis and a category axis, upright or across, with target lines
//!   and a legend that hides stacks), in palette colours by meaning
//!   ([`roles`]), with every value label drawn from the numeric table
//!   ([`labels::Split`]), so a chart shapes no value text. A pointer over
//!   a category shows its readout, and a click on a bar runs the app's
//!   pick ([`hover`]); neither lays anything out. A window that draws
//!   charts registers [`CATALOG`] (the `kui` facade does).
//!
//! Nothing here allocates once a container's capacity is reserved and a
//! locale is made. The crate sits above the widgets on their public API
//! alone, and re-exports the locale types its API names ([`locale`]), so an
//! app that names only `kui` can write a chart's money axis.

#![forbid(unsafe_code)]
#![deny(clippy::must_use_candidate)]

#[cfg(any(test, feature = "testing"))]
pub mod ab;
mod axis;
pub mod bars;
mod chart;
mod data;
pub mod hover;
mod kinds;
pub mod labels;
mod legend;
mod parts;
mod plot;
mod readout;
pub mod roles;
pub mod series;
pub mod ticks;

pub use axis::{MAX_X_LABELS, X_LABEL_GAP};
pub use chart::{BarChart, DEFAULT_SIZE, Hidden, Stack, ValueAxis};
pub use data::{CatLabel, Cats, LABEL_MAX, Month, Slices};
pub use hover::{Hit, Hover, OnPick, Pick};
pub use legend::{Legend, MAX_ENTRIES, SWATCH};
pub use parts::{CATALOG, READOUT};
pub use plot::TARGET_WIDTH;
pub use roles::{Role, paint, series_paint};
pub use series::Series;

/// The locale types kui-chart's API names, for an app that names only the
/// `kui` facade.
///
/// Amounts ([`Fixed`](locale::Fixed)), currencies, the locale, civil dates
/// and their forms. [`Month`] is kui-chart's own (a civil
/// month, which kui-locale does not have yet).
pub mod locale {
    pub use crate::data::Month;
    pub use kui_locale::{
        CivilDate, CivilDateTime, Currency, DateForm, DateText, Figure, Fixed, Fmt, Locale,
        MAX_SCALE, Weekday,
    };
}
