//! A component's remembered values: its `own` claims a slot, reads the
//! value the last run left before the component's first view, and writes
//! a new one, which the window hands its session.

use std::borrow::Cow;
use std::sync::Mutex;

use kui_core::cells::Local;
use kui_core::phase::{Config, Phases, RememberChange, RememberHandOff};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_types::{RememberKey, Remembered};
use kui_widgets::{AppRoot, Component, OwnCx, Ui};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 16 << 10,
    segments: 32,
    runs: 64,
    edits: 32,
    ids: 64,
};

const SPLIT: RememberKey = RememberKey::new("ledger.split");

kui_core::state! {
    /// The split's fraction, made from the remembered one.
    struct Split {
        at: Local<f64>,
    }
}

/// What the split's view read, in order.
static VIEWED: Mutex<Vec<f64>> = Mutex::new(Vec::new());

#[derive(PartialEq)]
struct SplitView;

impl Component for SplitView {
    const OWNS: bool = true;

    fn own(&self, cx: &mut OwnCx<'_>) {
        let slot = cx.remember_slot(SPLIT, 0);
        let at = match cx.restored(slot) {
            Some(Remembered::Num(at)) => at,
            _ => 0.5,
        };
        // The split clamps a value the last run left out of its range,
        // and remembers the clamped one.
        let at = at.clamp(0.1, 0.9);
        cx.remember(slot, Remembered::Num(at));
        cx.state(|s| Split { at: s.local(at) }).expect("room");
    }

    fn view(&self, ui: &mut Ui<'_>) {
        let split = ui.own::<Split>();
        VIEWED.lock().unwrap().push(*ui.read(&ui.state(split).at));
    }
}

/// The window's root: a root component owns no state, so the split is
/// its child.
#[derive(PartialEq)]
struct Page;

impl Component for Page {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(SplitView);
    }
}

#[test]
fn a_components_own_builds_its_first_view_from_a_remembered_value() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 200, 1.0);
    let themes = {
        let mut lease = unrooted.lease();
        lease.restore_remembered([(Cow::Borrowed("ledger.split"), 0, Remembered::Num(0.95), 4)]);
        kui_widgets::probe::THEME.install(&mut lease)
    };
    let mut phases = unrooted.root(AppRoot::new(themes, Page));
    phases.frame(false, &mut FrameDelta::with_capacity(DELTA));
    assert_eq!(
        *VIEWED.lock().unwrap(),
        [0.9],
        "the first view did not read the remembered value, clamped"
    );
    let mut hand_off = RememberHandOff::default();
    assert!(phases.take_remembered(&mut hand_off));
    let mut handed = Vec::new();
    hand_off.drain(|change| {
        if let RememberChange::Set { key, sub, value } = change {
            handed.push((key.to_owned(), sub, value));
        }
    });
    assert_eq!(
        handed,
        [("ledger.split".to_owned(), 0, Some(Remembered::Num(0.9)))],
        "the clamped value was not handed to the session"
    );
}
