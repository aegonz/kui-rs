//! [`kui::Setup::follow_system`] (`WT2`, `F-219`, `F-350`): a window holds
//! the scheme that matches the OS colour scheme from its first frame, opens
//! on that scheme's background, and switches with it, its background following the scheme's `Bg` through
//! [`kui::DEFAULT_CLEAR_SLOT`] with no lane run; a motion or power change
//! keeps a scheme the app chose; the app's other appearance handlers run
//! around it in registration order.

// The facade takes no dev-dependency (kui-core's `tests/dependency_gate.rs`):
// these run with `--features testing`, and in a workspace test run, where
// kui-reference's dev-dependency turns `testing` on.
#![cfg(all(feature = "testing", feature = "default-theme"))]

use std::sync::{Arc, Mutex};

use kui::prelude::*;
use kui::testing::{Env, Harness, fonts_for};
use kui::theme::{Scheme, SchemeId, Srgb, Themes};

/// A light scheme: the default theme's with a light background.
const LIGHT: Scheme = kui::theme_rubber::DARK_TITANIUM
    .derive("Probe Light")
    .with(Token::Bg, Srgb::hex(0xf2_f5_fa));

#[derive(PartialEq)]
struct Blank;

impl Component for Blank {
    fn view(&self, _ui: &mut Ui<'_>) {}
}

/// The default theme's window opening in the OS scheme `scheme`, following
/// it between the theme's scheme and [`LIGHT`]; `log` records the other
/// handlers.
fn window(scheme: SystemColorScheme, log: &Arc<Mutex<Vec<String>>>) -> (Harness, Themes, SchemeId) {
    let app = App::new(kui::theme_rubber::THEME);
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let (before, after) = (Arc::clone(log), Arc::clone(log));
    let mut handles = None;
    let harness = Harness::with_options(
        Env::PANEL.with_system_color_scheme(scheme).with_pixels(),
        app.options(),
        |cx| {
            app.setup(cx, |cx| {
                let themes = cx.themes();
                let light = themes.add_scheme(cx.lease(), LIGHT);
                cx.on_color_scheme(move |cx| {
                    before
                        .lock()
                        .expect("log")
                        .push(format!("before {:?}", cx.system_color_scheme()));
                });
                cx.follow_system(SchemeId::INSTALLED, light);
                cx.on_color_scheme(move |cx| {
                    let held = themes.scheme(cx.lease());
                    after
                        .lock()
                        .expect("log")
                        .push(format!("after {}", held == light));
                });
                handles = Some((themes, light));
                Blank
            })
        },
    );
    let (themes, light) = handles.expect("the setup ran");
    (harness, themes, light)
}

#[test]
fn a_window_opening_light_holds_the_light_scheme_from_its_first_frame() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (mut harness, themes, light) = window(SystemColorScheme::Light, &log);
    assert_eq!(
        harness.opened_on(),
        Some(LIGHT.layer_background()),
        "the window opens on the light background, before its first frame"
    );
    harness.steps(2);
    assert_eq!(themes.scheme(&harness.core_mut().lease()), light);
    assert_eq!(
        harness.core().background(),
        Some(LIGHT.layer_background()),
        "the background follows the light Bg"
    );
    assert!(log.lock().expect("log").is_empty(), "no change at open");
}

/// A cross-fade the app sets before following the system fades no
/// opening: the window settles at once on the OS scheme.
#[test]
fn a_crossfade_set_first_does_not_fade_the_opening() {
    let app = App::new(kui::theme_rubber::THEME);
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let harness = Harness::with_options(
        Env::PANEL
            .with_system_color_scheme(SystemColorScheme::Light)
            .with_pixels(),
        app.options(),
        |cx| {
            app.setup(cx, |cx| {
                let themes = cx.themes();
                themes.set_crossfade(cx.lease(), Themes::SCHEME_FADE);
                let light = themes.add_scheme(cx.lease(), LIGHT);
                cx.follow_system(SchemeId::INSTALLED, light);
                Blank
            })
        },
    );
    assert!(
        !harness.core().phases().palette_fading(),
        "the opening switch is instant"
    );
    assert_eq!(harness.core().background(), Some(LIGHT.layer_background()));
}

#[test]
fn the_window_switches_with_the_os_and_its_background_follows_with_no_lane_run() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (mut harness, themes, light) = window(SystemColorScheme::Dark, &log);
    harness.steps(3);
    let dark_bg = kui::theme_rubber::DARK_TITANIUM.layer_background();
    assert_eq!(harness.opened_on(), Some(dark_bg), "it opens dark");
    assert_eq!(
        themes.scheme(&harness.core_mut().lease()),
        SchemeId::INSTALLED
    );
    assert_ne!(harness.core().background(), Some(LIGHT.layer_background()));

    harness.color_scheme(SystemColorScheme::Light);
    let step = harness.steps(2);
    assert_eq!(themes.scheme(&harness.core_mut().lease()), light);
    assert_eq!(harness.core().background(), Some(LIGHT.layer_background()));
    assert_eq!(
        step.visits.nodes_visited(),
        0,
        "a scheme switch is palette writes alone"
    );
    assert_eq!(
        *log.lock().expect("log"),
        ["before Light", "after true"],
        "the other handlers run around it, in order"
    );

    harness.color_scheme(SystemColorScheme::Dark);
    harness.steps(2);
    assert_eq!(
        themes.scheme(&harness.core_mut().lease()),
        SchemeId::INSTALLED
    );
    assert_eq!(harness.core().background(), Some(dark_bg));
}

#[test]
fn a_motion_or_power_change_keeps_the_scheme_the_app_chose() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (mut harness, themes, light) = window(SystemColorScheme::Dark, &log);
    harness.steps(2);
    harness.edit(|lease| {
        assert!(themes.set_scheme(lease, light), "the app picks light");
    });
    harness.steps(2);
    harness.system_preferences(true, true);
    harness.steps(2);
    assert_eq!(
        themes.scheme(&harness.core_mut().lease()),
        light,
        "Reduce Motion and Low Power switch no scheme"
    );
    assert!(log.lock().expect("log").is_empty(), "no scheme handler ran");
}
