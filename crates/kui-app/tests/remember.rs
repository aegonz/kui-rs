//! Remembered values through a window (design 1.12 §3.8, S2): restored
//! before the app's setup reads them, handed to the session at the end of
//! the step that wrote them and at the close, and nothing handed while the
//! window idles.

use std::sync::{Arc, Mutex, PoisonError};

use kui_app::testing::{Env, Harness};
use kui_app::{AppEvent, CoreWindow, WindowOptions};
use kui_core::phase::Body;
use kui_host::app::window_loop::UiCore;
use kui_types::{RememberKey, Remembered};

const SPLIT: RememberKey = RememberKey::new("ledger.split");
const TAB: RememberKey = RememberKey::new("ledger.tab");

/// A root with nothing to show.
struct Blank;

impl Body for Blank {}

fn value(harness: &mut Harness, key: RememberKey, sub: u16) -> Option<Remembered> {
    harness
        .session_snapshot()
        .get(&(key.name().to_owned(), sub))
        .copied()
}

/// Test 36 (`remember_restores_before_first_frame`), the window's half:
/// the app's setup reads the value the last run saved, before the window's
/// first frame, so a view can build that frame from it. The claim alone
/// hands nothing over: the session already holds the value, and a launch
/// that changes nothing does not save.
#[test]
fn remember_restores_before_first_frame() {
    let read = Arc::new(Mutex::new(None));
    let mut harness = Harness::with_restored(
        Env::PANEL,
        WindowOptions::default(),
        [(SPLIT, 0, Remembered::Num(0.28))],
        {
            let read = Arc::clone(&read);
            move |setup| {
                let slot = setup.remember_slot(SPLIT, 0);
                *read.lock().unwrap_or_else(PoisonError::into_inner) = Some(setup.restored(slot));
                Blank
            }
        },
    );
    assert_eq!(
        *read.lock().unwrap_or_else(PoisonError::into_inner),
        Some(Some(Remembered::Num(0.28))),
        "the setup did not read the restored value"
    );
    assert_eq!(value(&mut harness, SPLIT, 0), Some(Remembered::Num(0.28)));
    assert_eq!(harness.session_marks(), 0, "a claim alone was handed over");
}

/// Test 39 (`idle_costs_nothing`), the remembered values' half: the
/// setup's write reaches the session once, and a window that then idles
/// marks its session changed no more.
#[test]
fn an_idle_window_hands_nothing_over() {
    let mut harness = Harness::with_restored(Env::PANEL, WindowOptions::default(), [], |setup| {
        let slot = setup.remember_slot(TAB, 0);
        assert_eq!(setup.restored(slot), None);
        setup.remember(slot, Remembered::Int(2));
        Blank
    });
    assert_eq!(value(&mut harness, TAB, 0), Some(Remembered::Int(2)));
    let marks = harness.session_marks();
    assert_eq!(marks, 1, "the setup's write was not handed over once");
    for _ in 0..10 {
        let _step = harness.step();
    }
    assert_eq!(
        harness.session_marks(),
        marks,
        "an idle step handed something over"
    );
}

/// A value a handler writes in a step reaches the session at the end of
/// that step, and one a close handler writes at the close, after the close
/// handlers.
#[test]
fn a_step_and_the_close_hand_their_writes_over() {
    let mut harness = Harness::with_restored(Env::PANEL, WindowOptions::default(), [], |setup| {
        let tab = setup.remember_slot(TAB, 0);
        let split = setup.remember_slot(SPLIT, 0);
        setup.on_app_event(move |cx, _| cx.remember(tab, Remembered::Int(3)));
        setup.on_close(move |lease| lease.remember(split, Remembered::Num(0.4)));
        Blank
    });
    assert_eq!(value(&mut harness, TAB, 0), None);
    let marks = harness.session_marks();
    harness.app_event(AppEvent::OpenUrl("kuiproof://tab".to_owned()));
    let _step = harness.step();
    assert_eq!(
        value(&mut harness, TAB, 0),
        Some(Remembered::Int(3)),
        "the step's write was not handed over at its end"
    );
    assert_eq!(harness.session_marks(), marks + 1);
    assert_eq!(value(&mut harness, SPLIT, 0), None);
    <CoreWindow as UiCore<()>>::finish(harness.core_mut());
    assert_eq!(
        value(&mut harness, SPLIT, 0),
        Some(Remembered::Num(0.4)),
        "the close handler's write was not handed over"
    );
}
