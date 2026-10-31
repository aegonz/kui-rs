//! Widget-level tests for `kui-calendar` using `kui_test::Harness`.

use std::sync::{Arc, Mutex};

use jiff::civil::{Date, Weekday};
use kui::component::LayoutModifiers;
use kui::component::primitives::TextView;
use kui::state::Binding;
use kui::style::Color;
use kui::{AnyView, Reactive, ReactiveContext};
use kui_calendar::{
    Calendar, CalendarCell, CalendarCellTheme, CalendarStyle, WeekdayHeader, WeekdayOrder,
    YearMonth, default_cell_renderer,
};
use kui_test::Harness;

fn date(year: i16, month: i8, day: i8) -> Date {
    Date::new(year, month, day).unwrap()
}

fn month(year: i16, month: i8) -> YearMonth {
    YearMonth::new(year, month).unwrap()
}

#[derive(Clone)]
struct TestTheme;

impl CalendarCellTheme for TestTheme {
    fn cell_text(&self) -> Color {
        Color::rgba(0xff, 0xff, 0xff, 0xff)
    }
    fn cell_text_oom(&self) -> Color {
        Color::rgba(0x80, 0x80, 0x80, 0xff)
    }
    fn cell_hover_bg(&self) -> Color {
        Color::rgba(0x40, 0x40, 0x40, 0xff)
    }
    fn cell_border(&self) -> Color {
        Color::rgba(0x60, 0x60, 0x60, 0xff)
    }
}

#[test]
fn weekday_header_renders_seven_labels_monday_first() {
    let style = CalendarStyle::default();
    let order = WeekdayOrder::MondayFirst;
    let mut harness =
        Harness::legacy(move || Box::new(WeekdayHeader::new(order).style(style.clone())));
    harness.pump_until_idle();
    let snapshot = harness.snapshot();
    for label in ["MON", "TUE", "WED", "THU", "FRI", "SAT", "SUN"] {
        assert!(
            snapshot.find_text(label).is_some(),
            "WeekdayHeader missing label {label}"
        );
    }
}

#[test]
fn weekday_header_sunday_first_order() {
    let style = CalendarStyle::default();
    let order = WeekdayOrder::SundayFirst;
    let mut harness =
        Harness::legacy(move || Box::new(WeekdayHeader::new(order).style(style.clone())));
    harness.pump_until_idle();
    let snapshot = harness.snapshot();
    for label in ["SUN", "MON", "TUE", "WED", "THU", "FRI", "SAT"] {
        assert!(snapshot.find_text(label).is_some());
    }
}

#[test]
fn default_cell_renderer_fires_on_select_callback() {
    let captured: Arc<Mutex<Vec<Date>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_clone = captured.clone();
    let renderer = default_cell_renderer(
        &TestTheme,
        Some(Arc::new(move |selected: Date| {
            captured_clone.lock().unwrap().push(selected);
        })),
    );

    let cell = CalendarCell {
        date: date(2024, 6, 14),
        is_current_month: true,
        is_today: false,
        is_weekend: false,
        weekday: Weekday::Friday,
        row: 2,
        col: 4,
    };

    // The root factory is consumed once, so the renderer can move directly
    // into the retained blueprint.
    let mut harness = Harness::legacy(move || renderer(cell));
    harness.pump_until_idle();
    // Find the button by accessibility label and click it.
    let handle = harness.find_by_label("Cell 2024-06-14");
    harness.click_handle(&handle);
    harness.pump_until_idle();

    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0], date(2024, 6, 14));
}

#[test]
fn calendar_accepts_explicit_today() {
    let explicit_today = date(2024, 6, 14);
    let rendered_today: Arc<Mutex<Vec<Date>>> = Arc::new(Mutex::new(Vec::new()));
    let rendered_today_clone = rendered_today.clone();

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let binding = ctx.state(0, || month(2024, 6));
            let captured = rendered_today_clone.clone();
            Calendar::new(binding, explicit_today)
                .show_weekday_header(false)
                .cell_renderer(move |cell: CalendarCell| {
                    if cell.is_today {
                        captured.lock().unwrap().push(cell.date);
                    }
                    Box::new(
                        TextView::new(format!("{}", cell.date.day()))
                            .frame_width(38.0)
                            .frame_height(38.0),
                    )
                })
        }))
    });
    harness.pump_until_idle();

    let marked = rendered_today.lock().unwrap();
    assert!(!marked.is_empty());
    assert!(
        marked
            .iter()
            .all(|&marked_date| marked_date == explicit_today)
    );
}

#[test]
fn calendar_renders_42_day_cells_for_given_month() {
    let rendered_dates: Arc<Mutex<Vec<Date>>> = Arc::new(Mutex::new(Vec::new()));
    let rendered_dates_clone = rendered_dates.clone();

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let binding = ctx.state(0, || month(2024, 6));
            let captured = rendered_dates_clone.clone();
            Calendar::new(binding, date(2024, 1, 1))
                .show_weekday_header(false)
                .cell_renderer(move |cell: CalendarCell| {
                    captured.lock().unwrap().push(cell.date);
                    Box::new(
                        TextView::new(format!("{}", cell.date.day()))
                            .frame_width(38.0)
                            .frame_height(38.0),
                    )
                })
        }))
    });
    harness.pump_until_idle();
    // The retained root factory runs once. The calendar's reactive grid may
    // still reconcile more than once while settling, so assert complete
    // 42-cell batches and their anchor rather than a factory-run detail.
    let dates = rendered_dates.lock().unwrap();
    assert!(
        !dates.is_empty() && dates.len().is_multiple_of(42),
        "Expected a multiple of 42 cells, got {}",
        dates.len()
    );
    // June 2024 Monday-first: each render batch should start May 27.
    let expected_start = date(2024, 5, 27);
    assert_eq!(
        dates[0], expected_start,
        "First cell of June 2024 (Mon-first) must be May 27"
    );
    // Check every batch has the same start date (idempotent render).
    for batch_start in (0..dates.len()).step_by(42) {
        assert_eq!(
            dates[batch_start], expected_start,
            "Batch at offset {batch_start} has wrong start date"
        );
    }
}

#[test]
fn calendar_rebuilds_when_viewed_month_changes() {
    // Capture the Binding out of the harness factory so we can drive it
    // externally after the first pump. The binding is created inside a
    // `'static` factory closure, so we need a thread-safe shared cell to
    // publish a Clone'd handle out to the test scope after the first pump.
    let binding_slot: Arc<Mutex<Option<Binding<YearMonth>>>> = Arc::new(Mutex::new(None));
    let binding_slot_for_factory = binding_slot.clone();

    // Capture the first-cell date of each rebuild so we can verify the
    // grid changes after the viewed_month binding is flipped.
    let first_cell_dates: Arc<Mutex<Vec<Date>>> = Arc::new(Mutex::new(Vec::new()));
    let first_cell_dates_clone = first_cell_dates.clone();

    let mut harness = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let binding = ctx.state(0, || month(2024, 6));
            *binding_slot_for_factory.lock().unwrap() = Some(binding.clone());
            let dates_capture = first_cell_dates_clone.clone();
            Calendar::new(binding, date(2024, 1, 1))
                .show_weekday_header(false)
                .cell_renderer(move |cell: CalendarCell| {
                    // Record only the first cell (row 0, col 0) to detect
                    // which month grid we're rendering.
                    if cell.row == 0 && cell.col == 0 {
                        dates_capture.lock().unwrap().push(cell.date);
                    }
                    Box::new(
                        TextView::new(format!("{}", cell.date.day()))
                            .frame_width(38.0)
                            .frame_height(38.0),
                    )
                })
        }))
    });
    harness.pump_until_idle();
    // Flip the month to July 2024.
    {
        let guard = binding_slot.lock().unwrap();
        let binding = guard
            .as_ref()
            .expect("binding must be captured after first pump");
        binding.set(month(2024, 7));
    }
    harness.pump_until_idle();
    let dates = first_cell_dates.lock().unwrap();
    assert!(
        dates.len() >= 2,
        "Expected at least 2 rebuild cycles, got {}",
        dates.len()
    );
    // June 2024 Mon-first: grid anchor is May 27 (Mon before June 1).
    let first = *dates.first().unwrap();
    assert_eq!(
        first,
        date(2024, 5, 27),
        "First build anchor must be May 27 (June 2024, Monday-first)"
    );
    // July 2024 Mon-first: July 1 is a Monday, so the grid anchor is July 1.
    let last = *dates.last().unwrap();
    assert_eq!(
        last,
        date(2024, 7, 1),
        "Post-flip build anchor must be July 1 (July 2024, Monday-first)"
    );
}
