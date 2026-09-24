//! Pure date-math tests for `YearMonth`. No KUI runtime needed.

use jiff::civil::{Date, Weekday};
use kui_calendar::{CalendarCell, WeekdayOrder, YearMonth};

fn date(year: i16, month: i8, day: i8) -> Date {
    Date::new(year, month, day).unwrap()
}

fn month(year: i16, month: i8) -> YearMonth {
    YearMonth::new(year, month).unwrap()
}

#[test]
fn year_month_rejects_invalid_or_unrenderable_months() {
    assert!(YearMonth::new(2024, 0).is_err());
    assert!(YearMonth::new(-9_999, 1).is_err());
    assert!(YearMonth::new(9_999, 12).is_err());
}

#[test]
fn navigation_is_checked_at_range_edges() {
    assert!(month(-9_999, 2).prev().is_err());
    assert!(month(9_999, 11).next().is_err());
    assert!(month(2024, 6).add_months(i32::MAX).is_err());
    assert!(month(2024, 6).add_years(i32::MAX).is_err());
}

#[test]
fn cells_require_explicit_today_and_use_jiff_weekdays() {
    let cells: Vec<_> = month(2024, 6)
        .cells(WeekdayOrder::MondayFirst, date(2024, 6, 14))
        .collect();
    assert_eq!(cells.len(), 42);
    assert_eq!(cells[0].date, date(2024, 5, 27));
    assert_eq!(cells.iter().filter(|cell| cell.is_today).count(), 1);
    assert_eq!(
        cells.iter().find(|cell| cell.is_today).unwrap().weekday,
        Weekday::Friday,
    );
}

#[test]
fn from_date_extracts_year_and_month() {
    let ym = YearMonth::from_date(date(2024, 6, 14)).unwrap();
    assert_eq!(ym.year(), 2024);
    assert_eq!(ym.month(), 6);
}

#[test]
fn year_month_is_copy_and_eq() {
    let a = month(2024, 6);
    let b = a;
    assert_eq!(a, b);
}

#[test]
fn prev_within_year() {
    assert_eq!(month(2024, 6).prev().unwrap(), month(2024, 5));
}

#[test]
fn prev_wraps_to_previous_year() {
    assert_eq!(month(2024, 1).prev().unwrap(), month(2023, 12));
}

#[test]
fn next_within_year() {
    assert_eq!(month(2024, 6).next().unwrap(), month(2024, 7));
}

#[test]
fn next_wraps_to_next_year() {
    assert_eq!(month(2024, 12).next().unwrap(), month(2025, 1));
}

#[test]
fn add_months_handles_positive_year_crossing() {
    assert_eq!(month(2024, 6).add_months(13).unwrap(), month(2025, 7));
}

#[test]
fn add_months_handles_negative_year_crossing() {
    assert_eq!(month(2024, 6).add_months(-13).unwrap(), month(2023, 5));
}

#[test]
fn add_years_offsets_year_only() {
    assert_eq!(month(2024, 6).add_years(-1).unwrap(), month(2023, 6));
    assert_eq!(month(2024, 6).add_years(5).unwrap(), month(2029, 6));
}

#[test]
fn first_day_is_first_of_month() {
    assert_eq!(month(2024, 6).first_day(), date(2024, 6, 1));
}

#[test]
fn last_day_in_30_day_month() {
    assert_eq!(month(2024, 6).last_day(), date(2024, 6, 30));
}

#[test]
fn last_day_in_january() {
    assert_eq!(month(2024, 1).last_day(), date(2024, 1, 31));
}

#[test]
fn last_day_in_december_handles_year_boundary() {
    assert_eq!(month(2023, 12).last_day(), date(2023, 12, 31));
}

#[test]
fn days_in_month_leap_february() {
    assert_eq!(month(2024, 2).days_in_month(), 29);
}

#[test]
fn days_in_month_non_leap_february() {
    assert_eq!(month(2023, 2).days_in_month(), 28);
}

#[test]
fn days_in_month_century_non_leap() {
    assert_eq!(month(1900, 2).days_in_month(), 28);
}

#[test]
fn days_in_month_400_year_leap() {
    assert_eq!(month(2000, 2).days_in_month(), 29);
}

#[test]
fn contains_inside_the_month() {
    let ym = month(2024, 6);
    assert!(ym.contains(date(2024, 6, 1)));
    assert!(ym.contains(date(2024, 6, 30)));
}

#[test]
fn contains_excludes_other_months() {
    let ym = month(2024, 6);
    assert!(!ym.contains(date(2024, 5, 31)));
    assert!(!ym.contains(date(2024, 7, 1)));
    assert!(!ym.contains(date(2023, 6, 15)));
}

#[test]
fn cells_returns_exactly_42_cells_monday_first() {
    let cells: Vec<CalendarCell> = month(2024, 6)
        .cells(WeekdayOrder::MondayFirst, date(2024, 1, 1))
        .collect();
    assert_eq!(cells.len(), 42);
}

#[test]
fn cells_returns_exactly_42_cells_sunday_first() {
    let cells: Vec<CalendarCell> = month(2024, 6)
        .cells(WeekdayOrder::SundayFirst, date(2024, 1, 1))
        .collect();
    assert_eq!(cells.len(), 42);
}

#[test]
fn cells_first_cell_is_start_of_week_containing_first_of_month() {
    // June 2024 starts on Saturday. Monday-first: first cell is Mon May 27.
    let first = month(2024, 6)
        .cells(WeekdayOrder::MondayFirst, date(2024, 1, 1))
        .next()
        .unwrap();
    assert_eq!(first.date, date(2024, 5, 27));
    assert!(!first.is_current_month);
    assert_eq!(first.row, 0);
    assert_eq!(first.col, 0);
}

#[test]
fn cells_sunday_first_starts_on_sunday() {
    // June 2024 starts on Saturday. Sunday-first: first cell is Sun May 26.
    let first = month(2024, 6)
        .cells(WeekdayOrder::SundayFirst, date(2024, 1, 1))
        .next()
        .unwrap();
    assert_eq!(first.date, date(2024, 5, 26));
}

#[test]
fn cells_marks_in_month_correctly() {
    let cells: Vec<CalendarCell> = month(2024, 6)
        .cells(WeekdayOrder::MondayFirst, date(2024, 1, 1))
        .collect();
    let in_month_count = cells.iter().filter(|cell| cell.is_current_month).count();
    assert_eq!(in_month_count, 30); // June has 30 days
}

#[test]
fn cells_handles_leap_february_2024() {
    let cells: Vec<CalendarCell> = month(2024, 2)
        .cells(WeekdayOrder::MondayFirst, date(2024, 1, 1))
        .collect();
    assert_eq!(cells.len(), 42);
    let in_month_count = cells.iter().filter(|cell| cell.is_current_month).count();
    assert_eq!(in_month_count, 29);
}

#[test]
fn cells_handles_non_leap_february() {
    let cells: Vec<CalendarCell> = month(2023, 2)
        .cells(WeekdayOrder::MondayFirst, date(2024, 1, 1))
        .collect();
    let in_month_count = cells.iter().filter(|cell| cell.is_current_month).count();
    assert_eq!(in_month_count, 28);
}

#[test]
fn cells_handles_year_boundary_january() {
    let cells: Vec<CalendarCell> = month(2024, 1)
        .cells(WeekdayOrder::MondayFirst, date(2024, 1, 1))
        .collect();
    // Jan 1 2024 is Monday, so first cell IS Jan 1.
    assert_eq!(cells[0].date, date(2024, 1, 1));
    assert!(cells[0].is_current_month);
}

#[test]
fn cells_handles_year_boundary_december() {
    let cells: Vec<CalendarCell> = month(2023, 12)
        .cells(WeekdayOrder::MondayFirst, date(2024, 1, 1))
        .collect();
    // Dec 1 2023 is Friday; Monday-first first cell is Mon Nov 27.
    assert_eq!(cells[0].date, date(2023, 11, 27));
    // 42nd cell (index 41) should be in January 2024.
    assert_eq!(cells[41].date.year(), 2024);
    assert_eq!(cells[41].date.month(), 1);
    assert!(!cells[41].is_current_month);
}

#[test]
fn cells_row_col_align_to_grid() {
    let cells: Vec<CalendarCell> = month(2024, 6)
        .cells(WeekdayOrder::MondayFirst, date(2024, 1, 1))
        .collect();
    for (index, cell) in cells.iter().enumerate() {
        assert_eq!(cell.row, index / 7);
        assert_eq!(cell.col, index % 7);
    }
}

#[test]
fn cells_weekend_flag_set_for_saturday_and_sunday() {
    for cell in month(2024, 6).cells(WeekdayOrder::MondayFirst, date(2024, 1, 1)) {
        let expected = matches!(cell.weekday, Weekday::Saturday | Weekday::Sunday);
        assert_eq!(
            cell.is_weekend, expected,
            "cell {} (weekday {:?}) had is_weekend={}",
            cell.date, cell.weekday, cell.is_weekend
        );
    }
}

#[test]
fn cells_marks_matching_cell_in_month_as_today() {
    let today = date(2024, 6, 14);
    let cells: Vec<CalendarCell> = month(2024, 6)
        .cells(WeekdayOrder::MondayFirst, today)
        .collect();
    let today_cells: Vec<&CalendarCell> = cells.iter().filter(|cell| cell.is_today).collect();
    assert_eq!(today_cells.len(), 1);
    assert_eq!(today_cells[0].date, today);
    assert!(today_cells[0].is_current_month);
}

#[test]
fn cells_marks_spillover_cell_if_today_is_spillover() {
    // June 2024 grid (Mon-first) starts May 27 and ends July 7.
    // Pick a today inside the leading spillover, e.g. May 28.
    let today = date(2024, 5, 28);
    let cells: Vec<CalendarCell> = month(2024, 6)
        .cells(WeekdayOrder::MondayFirst, today)
        .collect();
    let today_cells: Vec<&CalendarCell> = cells.iter().filter(|cell| cell.is_today).collect();
    assert_eq!(today_cells.len(), 1);
    assert_eq!(today_cells[0].date, today);
    assert!(!today_cells[0].is_current_month);
}

#[test]
fn cells_has_no_today_when_explicit_today_is_outside_grid() {
    let cells: Vec<CalendarCell> = month(2024, 6)
        .cells(WeekdayOrder::MondayFirst, date(2024, 1, 1))
        .collect();
    assert_eq!(cells.iter().filter(|cell| cell.is_today).count(), 0);
}
