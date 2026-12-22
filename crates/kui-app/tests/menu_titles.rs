//! A window's run-time menu titles reach its host's cell with no wake of
//! the main thread and no frame of their own: the menu reads them as it
//! opens (kui-host's `tests/menu_titles.rs` checks that side).

use std::sync::Arc;
use std::time::Duration;

use kui_app::CoreWindow;
use kui_app::testing::{Env, Harness};
use kui_core::phase::Config;
use kui_host::app::host_calls::HostCallCell;
use kui_host::event::WindowEvent;
use kui_host::window::WindowId;
use kui_types::{CheckedBar, CommandId, Item, Menu, assert_bar, plain};

/// Retitled.
const TOTALS: CommandId = CommandId(1);

const BAR: CheckedBar = assert_bar(&[
    Menu::app(&[]),
    Menu::new(
        plain("View"),
        &[Item::new(plain("Show Totals"), TOTALS).retitled()],
    ),
    Menu::Edit,
]);

/// The title the host's cell holds for Show Totals.
fn shown(calls: &HostCallCell) -> String {
    let entry = BAR.index().title_entry(TOTALS).expect("retitled");
    calls.titles().entry(entry).0.as_str().to_owned()
}

/// A title change wakes nothing: the setup's reaches the cell as it is
/// attached; a lease's at the end of its step, visible, with the frames
/// and builds of an edit that writes nothing and no wake of the main
/// thread; and covered, with no frame. The control for the wakes: a beep
/// written by the same lease wakes the host once.
#[test]
fn titles_wake_nothing() {
    let config = Config {
        menu_bar: &BAR,
        ..Config::default()
    };
    let (calls, sink) = HostCallCell::counting(WindowId::next());
    let attached = Arc::clone(&calls);
    let mut harness = Harness::with_attached(Env::PANEL, config, (), |mut core: CoreWindow| {
        core.phases_mut()
            .lease()
            .set_command_title(TOTALS, "Set Up");
        assert_eq!(shown(&attached), "", "a new cell's");
        core.with_host_calls(attached)
    });
    assert_eq!(shown(&calls), "Set Up", "the setup's, attached");
    harness.steps(4);
    harness.edit(|_| {});
    let control = harness.steps(4);
    let wakes = sink.wakes();
    harness.edit(|lease| lease.set_command_title(TOTALS, "Hide Totals"));
    let titled = harness.steps(4);
    assert_eq!(
        shown(&calls),
        "Hide Totals",
        "at the end of the lease's step"
    );
    assert_eq!(
        (titled.frames, titled.builds),
        (control.frames, control.builds),
        "no frame of its own"
    );
    assert_eq!(sink.wakes(), wakes, "no main-thread wake");
    harness.send(WindowEvent::Occluded { occluded: true });
    let covered = harness.now();
    harness.run_until(covered);
    let presents = harness.presents();
    harness.edit(|lease| lease.set_command_title(TOTALS, "Show All"));
    harness.run_until(covered + Duration::from_secs(1));
    assert_eq!(shown(&calls), "Show All", "covered");
    assert_eq!(harness.presents(), presents, "no frame while covered");
    assert_eq!(sink.wakes(), wakes, "no main-thread wake, covered");
    harness.edit(|lease| lease.beep());
    assert_eq!(
        sink.wakes(),
        wakes + 1,
        "the control: a beep wakes the host"
    );
}
