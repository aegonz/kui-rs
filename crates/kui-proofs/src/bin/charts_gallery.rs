//! Bar charts in one window, to look at: stacked monthly spending with a
//! legend that hides categories, one month against its budget as
//! horizontal bars with over and under in their own colours, and money in
//! and out by month as grouped bars. It judges nothing and runs until its
//! window closes.
//!
//! The monthly chart is the rollup example's ([`charts_rollup`]): exact
//! sums of 400 made-up transactions, month by category.
//!
//! ```text
//! cargo run -p kui-proofs --release --bin charts_gallery
//! ```

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the rollup's edits and their undo run in its test; the window draws a fresh rollup"
    )
)]
#[path = "../charts_rollup.rs"]
mod charts_rollup;

use std::process::ExitCode;
use std::sync::Arc;

use charts_rollup::{Books, fresh, sample};
use kui_app::{SetupCx, WindowOptions, run};
use kui_chart::locale::Currency;
use kui_chart::{BarChart, CatLabel, Cats, Legend, Month, Stack, ValueAxis};
use kui_core::cells::Local;
use kui_core::layout::EdgeInsets;
use kui_core::phase::{Config, StateId};
use kui_text::{FontLibrary, FontLibraryBuilder, StyleId, SystemFonts, TextOverflow, TextStyle};
use kui_theme_rubber::{RUBBER_GLYPHS, THEME};
use kui_types::Size;
use kui_types::icon::IconSet;
use kui_widgets::{ChromeBlock, Component, Label, Token, Ui};

/// A chart's caption: 13 pt, one line.
const CAPTION: StyleId = StyleId::at(0);
/// The value labels: 11 pt figures, one line.
const FIGURES: StyleId = StyleId::at(1);
/// The category labels and legend names: 11 pt, one line, never cut.
const NAMES: StyleId = StyleId::at(2);

/// The window's text styles, in the order of the ids above.
fn styles() -> [TextStyle; 3] {
    let small = TextStyle::default().font_size(11.0).single_line();
    [
        TextStyle::default().font_size(13.0).single_line(),
        small.numeric(),
        small.overflow(TextOverflow::Visible),
    ]
}

/// The spending categories.
const CATS: [&str; 6] = [
    "Groceries",
    "Housing",
    "Transport",
    "Dining out",
    "Utilities",
    "Health",
];

/// This month's budget a category, in cents.
const BUDGET: [i64; 6] = [60_000, 180_000, 25_000, 20_000, 30_000, 15_000];

/// The month the budget chart shows (December).
const THIS_MONTH: usize = 11;

kui_core::state! {
    /// The budget chart's and the money chart's data.
    struct Plan {
        /// This month's spending a category, one stack.
        spent: Local<Cats>,
        /// The budget a category, one stack.
        budget: Local<Cats>,
        /// Money in and out by month.
        flow: Local<Cats>,
    }
}

/// The twelve months of 2026.
fn months() -> Vec<CatLabel> {
    (1..=12)
        .map(|m| CatLabel::Month(Month::new(2026, m).expect("a month")))
        .collect()
}

/// The categories as labels.
fn cats() -> Vec<CatLabel> {
    CATS.iter().map(|n| CatLabel::text(n)).collect()
}

/// One stack named `name` of `minor` a category.
fn one_stack(name: &str, minor: &[i64]) -> Cats {
    let mut out = Cats::with_capacity(CATS.len(), 1);
    out.set_from(&cats(), &[CatLabel::text(name)], minor, 2);
    out
}

/// Money in (each month's spending plus a margin that swings) and out (the
/// spending, negative), by month.
fn flow(by_month: &Cats) -> Cats {
    let mut minor = Vec::new();
    for m in 0..by_month.cats().len() {
        let out: i64 = by_month.row(m).iter().sum();
        let margin = [40_000, -30_000, 15_000][m % 3];
        minor.extend([out + margin, -out]);
    }
    let mut cats = Cats::with_capacity(by_month.cats().len(), 2);
    let stacks = [CatLabel::text("In"), CatLabel::text("Out")];
    cats.set_from(by_month.cats(), &stacks, &minor, 2);
    cats
}

/// The three charts, one under another, each under its caption.
#[derive(PartialEq)]
struct Gallery {
    books: StateId<Books>,
    plan: StateId<Plan>,
}

impl Component for Gallery {
    fn view(&self, ui: &mut Ui<'_>) {
        let usd = ValueAxis::money(Currency::code(*b"USD"));
        ui.padding(EdgeInsets::all(16.0)).show(|ui| {
            ui.column().gap(10.0).show(|ui| {
                ui.add(Label::text("Spending by month", CAPTION));
                ui.add(
                    BarChart::new(Books::by_month(self.books))
                        .value_axis(usd)
                        .legend(Legend::toggles())
                        .styles(FIGURES, NAMES),
                );
                ui.add(Label::text("December against its budget", CAPTION));
                ui.add(
                    BarChart::new(Plan::spent(self.plan))
                        .horizontal()
                        .target(Plan::budget(self.plan))
                        .over_under(true)
                        .value_axis(usd)
                        .styles(FIGURES, NAMES),
                );
                ui.add(Label::text("Money in and out", CAPTION));
                ui.add(
                    BarChart::new(Plan::flow(self.plan))
                        .stack(Stack::Grouped)
                        .value_axis(usd)
                        .legend(Legend::names())
                        .styles(FIGURES, NAMES),
                );
            });
        });
    }
}

/// The system's fonts and Soft Rubber's icons.
fn fonts() -> Arc<FontLibrary> {
    let sets: Vec<&'static IconSet> = RUBBER_GLYPHS.sets().to_vec();
    Arc::new(
        FontLibraryBuilder::default()
            .system_fonts(SystemFonts::Curated)
            .icon_sets(&sets)
            .build(),
    )
}

fn main() -> ExitCode {
    let options = WindowOptions {
        title: "kui: bar charts".to_owned(),
        size: Size::new(960.0, 880.0),
        resizable: true,
        config: Config {
            nodes: 512,
            rows: 128,
            ..Config::default()
        }
        .with_text(THEME.text_config(fonts(), &styles())),
        background: THEME.layer_background(),
        clear_slot: Some(ChromeBlock::AMBIENT.base() + Token::Bg as u16),
        ..WindowOptions::default()
    };
    let opened = run(options, |cx: &mut SetupCx<'_>| {
        let themes = THEME.install_with(cx.lease(), &[&kui_chart::CATALOG]);
        let (months, cats) = (months(), cats());
        let txs = sample(400, months.len(), cats.len(), 0x2545_f491_4f6c_dd1d);
        let by_month = fresh(&txs, &months, &cats, 2);
        let spent = one_stack("Spent", by_month.row(THIS_MONTH));
        let (budget, money) = (one_stack("Budget", &BUDGET), flow(&by_month));
        let plan = cx.insert_state(|c| Plan {
            spent: c.local(spent),
            budget: c.local(budget),
            flow: c.local(money),
        });
        let books = cx.insert_state(|c| Books {
            txs: c.local(txs),
            by_month: c.local(by_month),
        });
        themes.root(Gallery { books, plan })
    });
    match opened {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("charts_gallery: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The money chart's two stacks are each month's spending: in is the
    /// spending plus the margin, out its negative.
    #[test]
    fn money_out_is_each_month_s_spending() {
        let (months, cats) = (months(), cats());
        let by_month = fresh(&sample(400, 12, 6, 3), &months, &cats, 2);
        let flow = flow(&by_month);
        for m in 0..12 {
            let spent: i64 = by_month.row(m).iter().sum();
            assert_eq!(flow.row(m)[1], -spent);
            assert_eq!(flow.row(m)[0] - spent, [40_000, -30_000, 15_000][m % 3]);
        }
    }
}
