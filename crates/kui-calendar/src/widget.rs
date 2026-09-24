//! The `Calendar` widget — month grid with consumer-provided cell rendering.

use std::sync::Arc;

use jiff::civil::Date;

use kui::AnyView;
use kui::state::Binding;

use crate::cell::{CalendarCell, WeekdayOrder};
use crate::month::YearMonth;
use crate::style::CalendarStyle;

type CellRenderer = Arc<dyn Fn(CalendarCell) -> Box<dyn AnyView> + Send + Sync>;

/// Renders a 6×7 month grid for the bound `YearMonth`. Each cell is
/// rendered by the consumer-provided `cell_renderer` closure (or a
/// minimal default if none is set).
///
/// Reads the `viewed_month` binding in a narrow reactive scope and rebuilds
/// only the month grid when it changes.
pub struct Calendar {
    viewed_month: Binding<YearMonth>,
    today: Date,
    cell_renderer: Option<CellRenderer>,
    weekday_order: WeekdayOrder,
    style: CalendarStyle,
    show_weekday_header: bool,
}

impl Calendar {
    /// Create a new `Calendar` driven by the given binding.
    ///
    /// Defaults: Monday-first, default style, weekday header shown,
    /// no cell renderer (falls back to a minimal day-number label).
    #[must_use]
    pub fn new(viewed_month: Binding<YearMonth>, today: Date) -> Self {
        Self {
            viewed_month,
            today,
            cell_renderer: None,
            weekday_order: WeekdayOrder::MondayFirst,
            style: CalendarStyle::default(),
            show_weekday_header: true,
        }
    }

    /// Provide a custom cell renderer.
    ///
    /// The closure receives one `CalendarCell` per grid cell per rebuild
    /// and must return a `Box<dyn AnyView>`. All 42 cells (including
    /// prev/next-month spillover) go through the renderer.
    #[must_use]
    pub fn cell_renderer<F>(mut self, f: F) -> Self
    where
        F: Fn(CalendarCell) -> Box<dyn AnyView> + Send + Sync + 'static,
    {
        self.cell_renderer = Some(Arc::new(f));
        self
    }

    /// Override the first-day-of-week convention.
    ///
    /// Default is `MondayFirst` (ISO 8601 / international convention).
    #[must_use]
    pub fn weekday_order(mut self, order: WeekdayOrder) -> Self {
        self.weekday_order = order;
        self
    }

    /// Override the visual style (cell size, spacing, header colors, etc.).
    #[must_use]
    pub fn style(mut self, style: CalendarStyle) -> Self {
        self.style = style;
        self
    }

    /// Show or hide the weekday-name header row above the grid.
    ///
    /// Default is `true`. Pass `false` when composing the grid inside a
    /// layout that already renders a shared header.
    #[must_use]
    pub fn show_weekday_header(mut self, show: bool) -> Self {
        self.show_weekday_header = show;
        self
    }
}

// ── View impl ────────────────────────────────────────────────────────────────

use kui::component::data::{DynView, DynViewElement, Reactive};
use kui::component::layout::{HStack, VStack};
use kui::component::primitives::TextView;
use kui::component::{BuildContext, LayoutModifiers, View};
use kui::layout::{HorizontalAlignment, VerticalAlignment};
use kui::reactive::ReactiveContext;

use crate::header::WeekdayHeader;

/// Build the 6-row grid + optional header for a given `YearMonth`.
///
/// Returns a `DynView` so heterogeneous consumer-provided cells remain erased
/// behind one concrete reactive-scope result.
fn build_month_view(
    viewed: YearMonth,
    today: Date,
    cell_renderer: Option<&CellRenderer>,
    weekday_order: WeekdayOrder,
    style: &CalendarStyle,
    show_weekday_header: bool,
) -> DynView {
    let renderer: CellRenderer = cell_renderer.cloned().unwrap_or_else(|| {
        Arc::new(|cell: CalendarCell| -> Box<dyn AnyView> {
            Box::new(
                TextView::new(format!("{}", cell.date.day()))
                    .frame_width(38.0)
                    .frame_height(38.0),
            )
        })
    });

    let spacing = style.cell_spacing;
    let mut rows: Vec<Box<dyn AnyView>> = Vec::with_capacity(6);
    let mut current_row: Vec<Box<dyn AnyView>> = Vec::with_capacity(7);
    for cell in viewed.cells(weekday_order, today) {
        current_row.push(renderer(cell));
        if current_row.len() == 7 {
            let row_children = std::mem::take(&mut current_row);
            rows.push(Box::new(
                HStack::new(row_children)
                    .spacing(spacing)
                    .alignment(VerticalAlignment::Center),
            ));
        }
    }

    let mut stack_children: Vec<Box<dyn AnyView>> = Vec::with_capacity(7);
    if show_weekday_header {
        stack_children.push(Box::new(
            WeekdayHeader::new(weekday_order).style(style.clone()),
        ));
    }
    for row in rows {
        stack_children.push(row);
    }

    DynView::new(Box::new(
        VStack::new(stack_children)
            .spacing(style.cell_spacing)
            .alignment(HorizontalAlignment::Center)
            .padding_insets(style.padding),
    ))
}

/// Build the retained reactive grid boundary. The binding is read by
/// reference through `ReactiveContext`, so only this scope owns the dependency
/// edge and the root blueprint remains static.
fn make_grid_view(
    viewed_month: Binding<YearMonth>,
    today: Date,
    cell_renderer: Option<CellRenderer>,
    weekday_order: WeekdayOrder,
    style: CalendarStyle,
    show_weekday_header: bool,
) -> DynView {
    DynView::new(Box::new(Reactive::scope(
        move |ctx: &mut ReactiveContext<'_>| {
            let viewed = ctx
                .read(&viewed_month)
                .expect("Calendar viewed_month binding owner must remain mounted");
            build_month_view(
                viewed,
                today,
                cell_renderer.as_ref(),
                weekday_order,
                &style,
                show_weekday_header,
            )
        },
    )))
}

impl View for Calendar {
    type Element = DynViewElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        make_grid_view(
            self.viewed_month.clone(),
            self.today,
            self.cell_renderer.clone(),
            self.weekday_order,
            self.style.clone(),
            self.show_weekday_header,
        )
        .build(ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        // A parent reconciliation supplies fresh props, while the retained
        // ReactiveElement transactionally preserves or replaces its exact
        // binding dependency during reconciliation.
        make_grid_view(
            self.viewed_month.clone(),
            self.today,
            self.cell_renderer.clone(),
            self.weekday_order,
            self.style.clone(),
            self.show_weekday_header,
        )
        .rebuild(element, ctx)
    }
}
