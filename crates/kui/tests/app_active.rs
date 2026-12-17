//! An [`App`]'s tooltips follow the app's active state (F-1085): the
//! window's setup hands the host's reports to its tip host, so a resign
//! closes the open tip, none opens while the app is inactive, and once it
//! is active again a new hover shows one. What the tip host does with the
//! state is kui-widgets' `tests/tip.rs`; the reports' route, kui-app's
//! `tests/app_active.rs`.

// The facade takes no dev-dependency (kui-core's `tests/dependency_gate.rs`):
// these run with `--features testing`, and in a workspace test run, where
// kui-reference's dev-dependency turns `testing` on.
#![cfg(all(feature = "testing", feature = "default-theme"))]

use std::time::Duration;

use kui::prelude::*;
use kui::testing::{Env, Harness, fonts_for};
use kui::widgets::Spacer;

/// One tip with no delay over the window's top left corner, 200 by 100.
#[derive(PartialEq)]
struct Corner;

impl Component for Corner {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.tip("Save the file", App::style_id(0))
            .delay(Duration::ZERO)
            .show(|ui| {
                ui.add(Spacer::fixed(Size::new(200.0, 100.0)));
            });
    }
}

fn window() -> Harness {
    let app = App::new(kui::theme_rubber::THEME).styles(&[TextStyle::default().font_size(12.0)]);
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    Harness::with_options(Env::PANEL, app.options(), |cx| app.setup(cx, |_| Corner))
}

/// The pointer leaves the tip and comes back, a step apart (a step's
/// moves fold into its last).
fn away_and_back(harness: &mut Harness) {
    harness.pointer_move(500.0, 300.0);
    let _ = harness.steps(2);
    harness.pointer_move(50.0, 40.0);
}

/// The pop-ups open in the window.
fn open(harness: &Harness) -> u8 {
    harness.core().phases().popups().open
}

#[test]
fn an_app_s_tooltips_close_as_it_resigns_and_open_only_while_it_is_active() {
    let mut harness = window();
    let _ = harness.steps(3);
    harness.pointer_move(50.0, 40.0);
    let _ = harness.steps(3);
    assert_eq!(open(&harness), 1, "the tip shows at once");

    harness.app_active(false);
    let _ = harness.steps(3);
    assert_eq!(open(&harness), 0, "the resign closes it");
    away_and_back(&mut harness);
    let _ = harness.steps(3);
    assert_eq!(open(&harness), 0, "a new hover while inactive shows none");

    harness.app_active(true);
    let _ = harness.steps(3);
    assert_eq!(open(&harness), 0, "back active, the pointer resting");
    away_and_back(&mut harness);
    let _ = harness.steps(3);
    assert_eq!(open(&harness), 1, "a new hover shows it");
}
