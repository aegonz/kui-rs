//! `WeekdayHeader` — the row of weekday labels above the calendar grid.

use jiff::civil::Weekday;
use kui::AnyView;
use kui::component::data::{DynView, DynViewElement};
use kui::component::layout::HStack;
use kui::component::primitives::TextView;
use kui::component::{BuildContext, LayoutModifiers, View};
use kui::layout::VerticalAlignment;

use crate::cell::WeekdayOrder;
use crate::style::CalendarStyle;

/// Single-row view: 7 weekday labels (Mon/Tue/.../Sun or Sun/Mon/...),
/// uppercase, dimmed for weekend cells.
pub struct WeekdayHeader {
    order: WeekdayOrder,
    style: CalendarStyle,
}

impl WeekdayHeader {
    /// Construct with the given weekday ordering and default style.
    #[must_use]
    pub fn new(order: WeekdayOrder) -> Self {
        Self {
            order,
            style: CalendarStyle::default(),
        }
    }

    /// Override the visual style.
    #[must_use]
    pub fn style(mut self, style: CalendarStyle) -> Self {
        self.style = style;
        self
    }

    fn compose(&self) -> Box<dyn AnyView> {
        let weekdays = ordered_weekdays(self.order);
        let children: Vec<Box<dyn AnyView>> = weekdays
            .into_iter()
            .map(|wd| {
                let label = weekday_label(wd);
                let color = if matches!(wd, Weekday::Saturday | Weekday::Sunday) {
                    self.style.weekday_header_weekend_color
                } else {
                    self.style.weekday_header_color
                };
                let mut text = TextView::new(label)
                    .font_size(self.style.weekday_header_font_size)
                    .bold()
                    .color(color);
                text.style.shape.letter_spacing = self.style.weekday_header_letter_spacing;
                Box::new(text.frame_width(self.style.cell_size.width)) as Box<dyn AnyView>
            })
            .collect();

        Box::new(
            HStack::new(children)
                .spacing(self.style.cell_spacing)
                .alignment(VerticalAlignment::Center),
        )
    }
}

impl View for WeekdayHeader {
    type Element = DynViewElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        DynView::new(self.compose()).build(ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        DynView::new(self.compose()).rebuild(element, ctx)
    }
}

fn ordered_weekdays(order: WeekdayOrder) -> [Weekday; 7] {
    match order {
        WeekdayOrder::MondayFirst => [
            Weekday::Monday,
            Weekday::Tuesday,
            Weekday::Wednesday,
            Weekday::Thursday,
            Weekday::Friday,
            Weekday::Saturday,
            Weekday::Sunday,
        ],
        WeekdayOrder::SundayFirst => [
            Weekday::Sunday,
            Weekday::Monday,
            Weekday::Tuesday,
            Weekday::Wednesday,
            Weekday::Thursday,
            Weekday::Friday,
            Weekday::Saturday,
        ],
    }
}

fn weekday_label(w: Weekday) -> String {
    match w {
        Weekday::Monday => "MON",
        Weekday::Tuesday => "TUE",
        Weekday::Wednesday => "WED",
        Weekday::Thursday => "THU",
        Weekday::Friday => "FRI",
        Weekday::Saturday => "SAT",
        Weekday::Sunday => "SUN",
    }
    .to_string()
}
