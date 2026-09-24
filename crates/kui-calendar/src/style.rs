//! `CalendarStyle` — geometry + colors for the calendar shell.
//!
//! Cell-state colors (today, selected, weekend stripe, holiday tint, dots)
//! are NOT in this struct because they belong to the consumer-provided
//! cell renderer.

use kui::layout::{EdgeInsets, Size};
use kui::style::Color;

#[derive(Clone, Debug)]
pub struct CalendarStyle {
    /// Each day cell's size. Default 38×38 to match the mockup.
    pub cell_size: Size,
    /// Gap between cells. Default 2.0 to match the mockup.
    pub cell_spacing: f32,
    /// Padding around the grid area. Default symmetric(8.0, 10.0).
    pub padding: EdgeInsets,
    /// Weekday-header label color.
    pub weekday_header_color: Color,
    /// Dimmed weekday-header color for Sat/Sun labels.
    pub weekday_header_weekend_color: Color,
    /// Weekday-header label font size. Default 9.5 to match the mockup.
    pub weekday_header_font_size: f32,
    /// Letter-spacing applied to weekday-header labels.
    /// Default 1.14 (equivalent to 0.12em at the default 9.5px font size).
    pub weekday_header_letter_spacing: f32,
}

impl Default for CalendarStyle {
    fn default() -> Self {
        Self {
            cell_size: Size::new(38.0, 38.0),
            cell_spacing: 2.0,
            padding: EdgeInsets::symmetric(8.0, 10.0),
            weekday_header_color: Color::rgba(0xae, 0xb8, 0xc5, 0xff),
            weekday_header_weekend_color: Color::rgba(0xae, 0xb8, 0xc5, 0x80),
            weekday_header_font_size: 9.5,
            weekday_header_letter_spacing: 1.14,
        }
    }
}
