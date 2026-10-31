//! client-app-shaped window chrome: top bar, watchlist, order book, status bar.

use std::sync::{Arc, OnceLock};

use kui::component::AnyView;
use kui::composites::{Spinner, reactive_text};
use kui::state::Observable;
use kui::style::Color;
use kui::{
    DynView, HStack, LayoutModifiers, Reactive, ReactiveContext, RectView, Spacer, SymbolDocument,
    SymbolView, TextView, VStack, VisualModifiers,
};

use crate::weights::ReplicaWeights;

/// Top bar height.
pub const TOP_BAR_HEIGHT: f32 = 40.0;
/// Watchlist width.
pub const WATCHLIST_WIDTH: f32 = 240.0;
/// Order-book width.
pub const BOOK_WIDTH: f32 = 220.0;
/// Status bar height.
pub const STATUS_BAR_HEIGHT: f32 = 24.0;

const NAV: [&str; 6] = [
    "Dashboard",
    "Charts",
    "Options",
    "Algos",
    "Orders",
    "Research",
];
const DOT_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><path d="M8 1a7 7 0 1 0 0 14A7 7 0 0 0 8 1z"/></svg>"#;

/// Observable chrome state shared with a scene.
#[derive(Clone)]
pub struct ChromeHandles {
    /// A symbol search is in flight: the search icon becomes the Spinner (STATE-13).
    pub search_pending: Observable<bool>,
    /// Top-bar clock, seconds of day.
    pub clock_s: Observable<u64>,
}

impl ChromeHandles {
    /// Idle chrome at 09:30:00.
    pub fn new() -> Self {
        Self {
            search_pending: Observable::new(false),
            clock_s: Observable::new(34_200),
        }
    }
}

impl Default for ChromeHandles {
    fn default() -> Self {
        Self::new()
    }
}

fn dot_icon() -> Arc<SymbolDocument> {
    static ICON: OnceLock<Arc<SymbolDocument>> = OnceLock::new();
    Arc::clone(ICON.get_or_init(|| {
        Arc::new(SymbolDocument::from_svg(DOT_SVG).expect("the chrome icon is valid SVG"))
    }))
}

fn text_color() -> Color {
    Color::rgb(0xcd, 0xd6, 0xf4)
}

fn muted_color() -> Color {
    Color::rgb(0x6c, 0x70, 0x86)
}

/// Navigation, search, clock and account.
pub fn top_bar(handles: &ChromeHandles) -> Box<dyn AnyView> {
    let pending = handles.search_pending.clone();
    let search_icon = Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
        if ctx.read(&pending) {
            DynView::new(Box::new(Spinner::new()))
        } else {
            DynView::new(Box::new(SymbolView::new(dot_icon()).size(12.0, 12.0)))
        }
    });
    let nav: Vec<Box<dyn AnyView>> = NAV
        .iter()
        .map(|label| {
            Box::new(
                HStack::new((
                    SymbolView::new(dot_icon()).size(14.0, 14.0),
                    TextView::new(*label).font_size(12.0).color(text_color()),
                ))
                .spacing(4.0)
                .padding(6.0),
            ) as Box<dyn AnyView>
        })
        .collect();
    let search = HStack::new((
        search_icon,
        TextView::new("Search symbols")
            .font_size(12.0)
            .color(muted_color()),
    ))
    .spacing(6.0)
    .padding(6.0)
    .background(RectView::new().fill(Color::rgb(0x1e, 0x1e, 0x2e)));
    let clock = reactive_text(handles.clock_s.clone(), |seconds: &u64| {
        format!(
            "{:02}:{:02}:{:02}",
            seconds / 3_600 % 24,
            seconds / 60 % 60,
            seconds % 60
        )
    });
    Box::new(
        HStack::new((
            HStack::new(nav).spacing(2.0),
            Spacer::min(12.0),
            search,
            Spacer::min(12.0),
            clock,
            TextView::new("Paper $100,000")
                .font_size(12.0)
                .color(text_color()),
        ))
        .spacing(8.0)
        .padding(6.0)
        .frame_height(TOP_BAR_HEIGHT)
        .fill_width()
        .background(RectView::new().fill(Color::rgb(0x18, 0x18, 0x25))),
    )
}

/// Symbol, last and change rows.
pub fn watchlist(rows: usize) -> Box<dyn AnyView> {
    let rows: Vec<Box<dyn AnyView>> = (0..rows)
        .map(|index| {
            let change = ((index * 37) % 200) as f64 / 100.0 - 1.0;
            let color = if change >= 0.0 {
                Color::rgb(0xa6, 0xe3, 0xa1)
            } else {
                Color::rgb(0xf3, 0x8b, 0xa8)
            };
            Box::new(
                HStack::new((
                    TextView::new(format!("SYM{index:03}"))
                        .font_size(12.0)
                        .color(text_color()),
                    Spacer::min(4.0),
                    TextView::new(format!("{:.2}", 100.0 + index as f64 * 1.37))
                        .font_size(12.0)
                        .color(text_color()),
                    TextView::new(format!("{change:+.2}%"))
                        .font_size(12.0)
                        .color(color),
                ))
                .spacing(6.0)
                .padding(4.0)
                .background(RectView::new().fill(Color::rgb(0x14, 0x1b, 0x26))),
            ) as Box<dyn AnyView>
        })
        .collect();
    Box::new(
        VStack::new(rows)
            .spacing(1.0)
            .frame_width(WATCHLIST_WIDTH)
            .fill_height(),
    )
}

/// Price, size and total rows.
pub fn order_book(rows: usize) -> Box<dyn AnyView> {
    let rows: Vec<Box<dyn AnyView>> = (0..rows)
        .map(|index| {
            let price = 737.0 + (index as f64 - rows as f64 / 2.0) * 0.05;
            Box::new(
                HStack::new((
                    TextView::new(format!("{price:.2}"))
                        .font_size(11.0)
                        .color(text_color()),
                    TextView::new(format!("{}", 100 + index * 13))
                        .font_size(11.0)
                        .color(muted_color()),
                    TextView::new(format!("{}", 1_000 + index * 131))
                        .font_size(11.0)
                        .color(muted_color()),
                ))
                .spacing(10.0)
                .padding(3.0),
            ) as Box<dyn AnyView>
        })
        .collect();
    Box::new(
        VStack::new(rows)
            .spacing(1.0)
            .frame_width(BOOK_WIDTH)
            .fill_height(),
    )
}

/// Connection, feed and version.
pub fn status_bar() -> Box<dyn AnyView> {
    Box::new(
        HStack::new((
            TextView::new("Connected")
                .font_size(11.0)
                .color(muted_color()),
            Spacer::min(8.0),
            TextView::new("Feed: live")
                .font_size(11.0)
                .color(muted_color()),
            TextView::new("v0.31.1")
                .font_size(11.0)
                .color(muted_color()),
        ))
        .spacing(12.0)
        .padding(4.0)
        .frame_height(STATUS_BAR_HEIGHT)
        .fill_width()
        .background(RectView::new().fill(Color::rgb(0x11, 0x11, 0x1b))),
    )
}

/// The main window: chrome around `center`.
pub fn workspace(
    center: Box<dyn AnyView>,
    handles: &ChromeHandles,
    weights: &ReplicaWeights,
) -> Box<dyn AnyView> {
    let body = HStack::new((
        DynView::new(watchlist(weights.chrome_watchlist_rows)),
        DynView::new(center).fill_width().fill_height(),
        DynView::new(order_book(weights.chrome_book_rows)),
    ))
    .spacing(4.0)
    .fill_width()
    .fill_height();
    Box::new(
        VStack::new((
            DynView::new(top_bar(handles)),
            body,
            DynView::new(status_bar()),
        ))
        .spacing(2.0)
        .background(RectView::new().fill(Color::rgb(0x0e, 0x0e, 0x16))),
    )
}

#[cfg(test)]
mod tests {
    use kui::CanvasView;
    use kui::composites::SpinnerElement;
    use kui_test::Harness;

    use super::*;
    use crate::census::{contains, harness_element_count};

    fn harness(handles: &ChromeHandles) -> Harness {
        let handles = handles.clone();
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(1512.0, 982.0)
            .build(move || {
                workspace(
                    Box::new(CanvasView::new(|_, _| {})),
                    &handles,
                    &ReplicaWeights::default(),
                )
            });
        harness.pump_until_idle();
        harness
    }

    #[test]
    fn the_chrome_alone_carries_most_of_client_app_element_count() {
        let mut harness = harness(&ChromeHandles::new());
        let count = harness_element_count(&mut harness);
        assert!(count >= 500, "chrome elements: {count}");
    }

    #[test]
    fn a_pending_search_shows_the_spinner() {
        let handles = ChromeHandles::new();
        let mut harness = harness(&handles);
        assert!(!contains::<SpinnerElement>(&mut harness));
        handles.search_pending.set(true);
        harness.pump_until_idle();
        assert!(contains::<SpinnerElement>(&mut harness));
    }
}
