//! Calendar month grid widget for the KUI framework.
//!
//! Provides one widget — [`Calendar`] — that renders a 6×7 grid for a
//! given [`YearMonth`] with consumer-supplied per-cell rendering.
//! Sibling crates like `kui-dashboard` provide higher-level widgets;
//! this crate stays focused on the calendar math + grid layout.
//!
//! # Quick start
//!
//! ```ignore
//! use jiff::civil::Date;
//! use kui::state::Binding;
//! use kui_calendar::{Calendar, CalendarCell, YearMonth, default_cell_renderer, WeekdayOrder};
//!
//! // Assume `binding: Binding<YearMonth>` is owned by a reactive scope
//! // (for example, from `ctx.state(0, || YearMonth::new(2024, 6).unwrap())`).
//! fn my_calendar(binding: Binding<YearMonth>) -> Calendar {
//!     let today = Date::new(2024, 6, 14).unwrap();
//!     Calendar::new(binding, today)
//!         .weekday_order(WeekdayOrder::MondayFirst)
//!         .show_weekday_header(true)
//! }
//! ```
//!
//! # Designing a custom renderer
//!
//! Pass a closure to [`Calendar::cell_renderer`] to take full control of
//! how each grid cell looks. The closure receives a [`CalendarCell`]
//! describing the date, its position in the grid, and whether it belongs
//! to the displayed month:
//!
//! ```ignore
//! use jiff::civil::Date;
//! use kui::component::primitives::TextView;
//! use kui_calendar::{Calendar, CalendarCell};
//!
//! Calendar::new(binding, Date::new(2024, 6, 14).unwrap()).cell_renderer(|cell: CalendarCell| {
//!     // dim out-of-month dates
//!     let label = if cell.is_current_month {
//!         format!("{}", cell.date.day())
//!     } else {
//!         String::new()
//!     };
//!     Box::new(TextView::new(label).frame_width(38.0).frame_height(38.0))
//! });
//! ```
//!
//! For a batteries-included renderer with hover effects and a click
//! callback, use [`default_cell_renderer`].
//!
//! Adjust the first-day-of-week convention via [`WeekdayOrder`]; override
//! visual geometry through [`CalendarStyle`].

pub mod cell;
pub mod header;
pub mod month;
pub mod style;
pub mod widget;

pub use cell::{CalendarCell, CalendarCellTheme, WeekdayOrder, default_cell_renderer};
pub use header::WeekdayHeader;
pub use month::YearMonth;
pub use style::CalendarStyle;
pub use widget::Calendar;
