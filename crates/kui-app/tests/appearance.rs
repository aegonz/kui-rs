//! The OS appearance through a kui-core window (`F-219`): the motion cap
//! Reduce Motion sets and Low Power Mode does not, the cap
//! held through setup and the lease, the app's appearance and colour-scheme
//! handlers, and the background a handler changes.

use std::sync::{Arc, Mutex};

use kui_app::testing::{Env, Harness};
use kui_app::{MotionMode, SystemAppearance, SystemColorScheme};
use kui_core::phase::Config;
use kui_host::event::WindowEvent;
use kui_types::Color;

const LIGHT_BG: Color = Color::rgb(244, 240, 232);

fn preferences(reduce_motion: bool, low_power: bool) -> WindowEvent {
    WindowEvent::SystemPreferencesChanged {
        reduce_motion,
        low_power,
    }
}

/// Only Reduce Motion caps motion, at `Off`. Low Power Mode is the same
/// rule as mains power: the window keeps `Full`, at open and on a change.
#[test]
fn reduce_motion_caps_motion_off_and_low_power_mode_caps_nothing() {
    let seen = Arc::new(Mutex::new(None));
    let seen_in_setup = Arc::clone(&seen);
    let mut harness = Harness::with_root(
        Env::PANEL.with_low_power(true),
        Config::default(),
        move |cx| {
            *seen_in_setup.lock().expect("setup") = Some(cx.motion_mode());
        },
    );
    assert_eq!(*seen.lock().expect("read"), Some(MotionMode::Full));
    assert_eq!(harness.core().motion_mode(), MotionMode::Full);
    assert!(harness.activity().low_power, "the loop has the flag");

    harness.send(preferences(true, true));
    harness.step();
    assert_eq!(harness.core().motion_mode(), MotionMode::Off);
    assert!(harness.activity().reduce_motion);

    harness.send(preferences(false, true));
    harness.step();
    assert_eq!(
        harness.core().motion_mode(),
        MotionMode::Full,
        "Low Power Mode alone caps nothing"
    );
    assert!(!harness.activity().reduce_motion && harness.activity().low_power);

    let _ = harness.steps(3);
    harness.send(preferences(false, false));
    let idle = harness.steps(3);
    assert_eq!(
        idle.builds, 0,
        "a Low Power change alone builds nothing: {idle:?}"
    );
    assert!(!harness.activity().low_power, "the loop has the flag");

    let reduced = Harness::new(Env::PANEL.with_reduce_motion(true), ());
    assert_eq!(reduced.core().motion_mode(), MotionMode::Off);
}

/// Reduce Motion at open caps the window before setup runs, so a setup or
/// lease request for `Full` does not lift it; when the OS lifts it, the
/// app's request returns.
#[test]
fn the_os_cap_holds_through_setup_and_the_lease_and_lifting_it_restores_the_request() {
    let mut harness = Harness::with_root(
        Env::PANEL.with_reduce_motion(true),
        Config::default(),
        |cx| {
            cx.set_motion_mode(MotionMode::Calm);
            assert_eq!(cx.motion_mode(), MotionMode::Off, "setup reads the cap");
        },
    );
    assert_eq!(harness.core().motion_mode(), MotionMode::Off);
    harness.edit(|lease| lease.set_motion_mode(MotionMode::Full));
    harness.step();
    assert_eq!(harness.core().motion_mode(), MotionMode::Off);
    harness.send(preferences(false, false));
    harness.step();
    assert_eq!(
        harness.core().motion_mode(),
        MotionMode::Full,
        "the lease's last request"
    );
}

/// Every appearance handler runs, in registration order; a colour-scheme
/// handler runs on a scheme change only; a handler's background reaches
/// the window once; an unchanged appearance runs nothing and builds
/// nothing.
#[test]
fn appearance_handlers_compose_and_a_scheme_handler_changes_the_background() {
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let (first, second, scheme) = (Arc::clone(&log), Arc::clone(&log), Arc::clone(&log));
    let mut harness = Harness::with_root(
        Env::PANEL.with_system_color_scheme(SystemColorScheme::Dark),
        Config::default(),
        move |cx| {
            assert_eq!(cx.system_color_scheme(), SystemColorScheme::Dark);
            cx.on_appearance(move |cx| {
                first.lock().expect("log").push(format!(
                    "first {:?} {}",
                    cx.system_color_scheme(),
                    cx.low_power()
                ));
            });
            cx.on_color_scheme(move |cx| {
                scheme
                    .lock()
                    .expect("log")
                    .push(format!("scheme {:?}", cx.system_color_scheme()));
                if cx.system_color_scheme() == SystemColorScheme::Light {
                    cx.set_background(LIGHT_BG);
                }
            });
            cx.on_appearance(move |cx| {
                second
                    .lock()
                    .expect("log")
                    .push(format!("second {}", cx.color_scheme_changed()));
            });
        },
    );
    assert!(log.lock().expect("log").is_empty(), "no handler at open");
    assert_eq!(harness.core().background(), None);

    harness.send(WindowEvent::ThemeChanged {
        scheme: SystemColorScheme::Light,
    });
    let step = harness.step();
    assert_eq!(
        *log.lock().expect("log"),
        ["first Light false", "scheme Light", "second true"]
    );
    assert_eq!(harness.core().background(), Some(LIGHT_BG));
    assert_eq!(
        step.builds, 0,
        "a scheme handler that only sets the background builds nothing"
    );
    assert_eq!(
        harness.core().appearance(),
        SystemAppearance {
            color_scheme: SystemColorScheme::Light,
            reduce_motion: false,
            low_power: false,
        }
    );

    log.lock().expect("log").clear();
    harness.send(preferences(false, true));
    let step = harness.step();
    assert_eq!(
        *log.lock().expect("log"),
        ["first Light true", "second false"],
        "a power change runs no scheme handler"
    );
    assert_eq!(step.builds, 0, "handlers that write nothing build nothing");

    log.lock().expect("log").clear();
    let builds = harness.core().builds();
    harness.send(WindowEvent::ThemeChanged {
        scheme: SystemColorScheme::Light,
    });
    harness.send(preferences(false, true));
    let step = harness.steps(3);
    assert!(log.lock().expect("log").is_empty(), "nothing changed");
    assert_eq!(step.builds, 0, "an unchanged appearance builds nothing");
    assert_eq!(harness.core().builds(), builds);
}
