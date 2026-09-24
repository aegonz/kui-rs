//! Per-cell types: `CalendarCell`, `WeekdayOrder`, `CalendarCellTheme` trait,
//! and the `default_cell_renderer` factory.

use jiff::civil::{Date, Weekday};

/// Which day starts the week.
///
/// `MondayFirst` matches ISO 8601 and most non-US conventions.
/// `SundayFirst` matches US default calendars.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WeekdayOrder {
    MondayFirst,
    SundayFirst,
}

impl WeekdayOrder {
    /// Number of leading days from the start-of-week up to (but not
    /// including) `weekday`. Used to compute the offset of the 1st of
    /// the month within the first grid row.
    #[must_use]
    pub fn offset_from_start(self, weekday: Weekday) -> i8 {
        match self {
            WeekdayOrder::MondayFirst => weekday.to_monday_zero_offset(),
            WeekdayOrder::SundayFirst => weekday.to_sunday_zero_offset(),
        }
    }
}

/// One cell in the calendar grid.
///
/// Passed to the consumer-provided `cell_renderer` once per cell per
/// rebuild. Carries enough context (date, position, week-day) for the
/// renderer to decide how to draw without knowing about the grid
/// internals.
#[derive(Clone, Copy, Debug)]
pub struct CalendarCell {
    pub date: Date,
    /// `false` for cells spilling over from the prev/next month.
    pub is_current_month: bool,
    /// Computed against the explicit `today` passed to the calendar grid.
    pub is_today: bool,
    /// True iff the date is Saturday or Sunday.
    pub is_weekend: bool,
    pub weekday: Weekday,
    /// Row index, `0..6`. The grid always renders 6 rows.
    pub row: usize,
    /// Column index, `0..7`.
    pub col: usize,
}

// ── Default cell renderer + CalendarCellTheme ──────────────────────────────

use std::sync::Arc;

use kui::AnyView;
use kui::component::LayoutModifiers;
use kui::component::primitives::TextView;
use kui::composites::{Button, ButtonStyle};
use kui::style::Color;

/// Theme hook for the default cell renderer. Apps with a `KuiControlTheme`
/// can blanket-impl this in their theme module so cells inherit the palette.
pub trait CalendarCellTheme {
    /// Text color for in-month cells.
    fn cell_text(&self) -> Color;
    /// Text color for out-of-month (spillover) cells.
    fn cell_text_oom(&self) -> Color;
    /// Background color when the cell is hovered.
    fn cell_hover_bg(&self) -> Color;
    /// Border / decorative ring color (available for consumer use).
    fn cell_border(&self) -> Color;
}

/// A minimal cell renderer: a clickable square showing the day number, with
/// hover state and a muted color for out-of-month cells.
///
/// Sufficient for
/// trivial calendars; client-app and other rich consumers ship their own.
///
/// # Arguments
/// - `theme` — color source; cloned once into the returned closure.
/// - `on_select` — optional callback invoked with the cell's date when
///   clicked. `None` disables click handling (no `Button` wrapper).
pub fn default_cell_renderer<T: CalendarCellTheme + Clone + Send + Sync + 'static>(
    theme: &T,
    on_select: Option<Arc<dyn Fn(Date) + Send + Sync>>,
) -> impl Fn(CalendarCell) -> Box<dyn AnyView> + Send + Sync + 'static {
    let theme = theme.clone();
    move |cell: CalendarCell| -> Box<dyn AnyView> {
        let text_color = if cell.is_current_month {
            theme.cell_text()
        } else {
            theme.cell_text_oom()
        };
        let label = TextView::new(format!("{}", cell.date.day()))
            .font_size(13.0)
            .color(text_color);
        if let Some(on_select) = on_select.clone() {
            let date = cell.date;
            let button = Button::new(label)
                .style(
                    ButtonStyle::new()
                        .background(Color::rgba(0, 0, 0, 0))
                        .background_hovered(theme.cell_hover_bg())
                        .corner_radius(6.0),
                )
                .accessibility_label(format!("Cell {}", cell.date))
                .on_click(move || on_select(date))
                .frame_width(38.0)
                .frame_height(38.0);
            Box::new(button)
        } else {
            Box::new(label.frame_width(38.0).frame_height(38.0))
        }
    }
}
