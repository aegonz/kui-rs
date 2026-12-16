//! The everyday controls in one window, a panel each, to look at: in both
//! themes, light and dark, and with motion reduced. It judges nothing and
//! runs until its window closes.
//!
//! The panels: the waits (spinner and busy bar), and the menu buttons (a
//! menu with shortcuts and a heading, one whose rows can mostly not be
//! picked, one with nothing to pick, and a 60-row one cut by the window).
//!
//! ```text
//! cargo run -p kui-proofs --release --bin controls_gallery
//! cargo run -p kui-proofs --release --bin controls_gallery -- --only spinner --seconds 60
//! ```
//!
//! With `--only spinner|stepped|bar|off` the window holds that one figure
//! and nothing else, and nobody needs to be at the screen. After
//! `--seconds` (60) the process prints one line and exits:
//!
//! ```text
//! controls_gallery: only spinner 60.0 s | display 120.0 Hz | built 7200 presented 7200 \
//!   | staged 3 waits 0 | build p50 0.21 p99 0.35 ms | build to present p50 0.60 p99 1.10 ms
//! ```
//!
//! - `staged`: the frames that wrote through the staging buffer, the frame
//!   before them still on the GPU; the others wrote in place. `waits`: the
//!   writes that waited for the GPU.
//! - `build`: the frame's build on the UI thread; `build to present`: from
//!   its start to its present call.
//!
//! The first second is left out of every number. `off` is the control: a
//! window at rest builds nothing. For the process's time and instructions
//! run it under `/usr/bin/time -l`.

#[allow(dead_code)]
#[path = "../showcase.rs"]
mod showcase;

use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kui_app::{FrameProbe, SetupCx, run};
use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::layout::{Cross, EdgeInsets, SizedBox};
use kui_core::phase::{Action, ActionCx, Lease, Marks, StateId};
use kui_frame::timings::{FrameStage, FrameTimings};
use kui_text::StyleId;
use kui_types::{Modifiers, NamedKey, Shortcut, ShortcutKey, Size};
use kui_widgets::menu::{MenuButton, MenuItem, MenuItems, RowMask};
use kui_widgets::{
    BusyBar, Button, Component, Elevation, Label, Lay, OnToggle, Spinner, Themes, Toggle, Token, Ui,
};
use showcase::Catalog;

/// 13 pt, one line.
const LABEL: StyleId = StyleId::at(0);
/// 11 pt, one line.
const CAPTION: StyleId = StyleId::at(1);
/// What `--only` leaves out of its numbers.
const WARM_UP: Duration = Duration::from_secs(1);
const USAGE: &str =
    "usage: controls_gallery [--only spinner|stepped|bar|off] [--seconds <whole seconds>]";

/// The one figure `--only` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Only {
    Spinner,
    Stepped,
    Bar,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Args {
    only: Option<Only>,
    seconds: u64,
}

fn parse(args: impl Iterator<Item = String>) -> Result<Args, String> {
    let (mut only, mut seconds, mut args) = (None, 60, args);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or(format!("{arg} needs a value"))?;
        match (arg.as_str(), value.as_str()) {
            ("--only", "spinner") => only = Some(Only::Spinner),
            ("--only", "stepped") => only = Some(Only::Stepped),
            ("--only", "bar") => only = Some(Only::Bar),
            ("--only", "off") => only = Some(Only::Off),
            ("--seconds", n) => match n.parse() {
                Ok(n @ 2..) => seconds = n,
                _ => return Err(format!("--seconds takes 2 or more, not {n}")),
            },
            _ => return Err(format!("{arg} {value}: unknown")),
        }
    }
    Ok(Args { only, seconds })
}

kui_core::state! {
    /// What the gallery's keys set.
    struct Controls {
        /// The waits are on.
        waiting: Local<bool>,
        motion: Local<MotionMode>,
        /// The last row a menu button picked, 0 for none yet.
        picked: Local<u32>,
    }
}

fn picked(cx: &mut ActionCx<'_>, st: StateId<Controls>, (): (), value: u32) {
    let _ = cx.update(st, |page, marks| page.picked.set(marks, value));
}

/// The edit menu's rows: a heading, shortcuts, a separator.
fn edit_items() -> MenuItems<u32> {
    let primary = |c| Shortcut::char(c, Modifiers::PRIMARY);
    MenuItems::new([
        MenuItem::heading("Edit"),
        MenuItem::new("Undo", 1).shortcut(primary('z')),
        MenuItem::new("Redo", 2)
            .shortcut(Shortcut::char('z', Modifiers::PRIMARY | Modifiers::SHIFT)),
        MenuItem::separator(),
        MenuItem::new("Cut", 3).shortcut(primary('x')),
        MenuItem::new("Copy", 4).shortcut(primary('c')),
        MenuItem::new("Paste", 5).shortcut(primary('v')),
        MenuItem::new("Delete", 6).shortcut(Shortcut::new(
            ShortcutKey::Named(NamedKey::Backspace),
            Modifiers::NONE,
        )),
        MenuItem::separator(),
        MenuItem::new("Select all", 7).shortcut(primary('a')),
    ])
}

/// A 60-row menu, taller than the window: type a letter to jump.
fn long_items() -> MenuItems<u32> {
    const NAMES: [&str; 12] = [
        "Amber", "Birch", "Cedar", "Dune", "Ember", "Fern", "Granite", "Harbor", "Iris", "Juniper",
        "Kelp", "Linen",
    ];
    MenuItems::new((0..60).map(|i| MenuItem::new(NAMES[i as usize % NAMES.len()], 100 + i)))
}

fn flip(page: &mut Controls, marks: &mut Marks) {
    page.waiting.edit(marks, |on| *on = !*on);
}

/// A motion key: the window's mode, and the choice kept for the keys.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SetMotion {
    themes: Themes,
    st: StateId<Controls>,
    mode: MotionMode,
}

impl OnToggle for SetMotion {
    fn toggle(&self, lease: &mut Lease<'_>) {
        self.themes.set_motion(lease, self.mode);
        let _ = lease.update(self.st, |page, marks| page.motion.set(marks, self.mode));
    }
}

#[derive(PartialEq)]
struct Gallery {
    catalog: Catalog,
    st: StateId<Controls>,
    only: Option<Only>,
    edit: MenuItems<u32>,
    long: MenuItems<u32>,
}

/// A captioned row on a raised surface.
fn panel(ui: &mut Ui<'_>, key: u64, caption: &'static str, row: impl FnOnce(&mut Ui<'_>)) {
    ui.surface(Elevation::Raised)
        .key(key)
        .padding(EdgeInsets::all(12.0))
        .show(|ui| {
            ui.column().gap(8.0).show(|ui| {
                ui.add(Label::text(caption, CAPTION).ink(Token::Muted));
                ui.row().gap(16.0).cross(Cross::Center).show(row);
            });
        });
}

impl Gallery {
    /// The window's theme and motion, and the waits' switch.
    fn keys(&self, ui: &mut Ui<'_>) {
        let (c, st) = (self.catalog, self.st);
        let page = ui.state(st);
        let (waiting, motion) = (*ui.read(&page.waiting), *ui.read(&page.motion));
        ui.row().gap(6.0).show(|ui| {
            let scheme = |scheme| c.themes.scheme_action(scheme);
            let feel = |feel| c.themes.feel_action(feel);
            ui.add(Button::labeled("Dark", LABEL, scheme(c.dark)));
            ui.add(Button::labeled("Light", LABEL, scheme(c.light)));
            ui.add(Button::labeled("Soft Rubber", LABEL, feel(c.rubber)));
            ui.add(Button::labeled("CNC Trough", LABEL, feel(c.trough)));
        });
        ui.row().gap(6.0).show(|ui| {
            let on = kui_core::phase::Action::on(st, flip);
            ui.add(Toggle::labeled(waiting, "Waiting", LABEL, on));
            for (key, (mode, name)) in (0_u64..).zip([
                (MotionMode::Full, "Motion: full"),
                (MotionMode::Calm, "calm"),
                (MotionMode::Off, "off"),
            ]) {
                let set = SetMotion {
                    themes: c.themes,
                    st,
                    mode,
                };
                ui.add(Toggle::labeled(motion == mode, name, LABEL, set).key(key));
            }
        });
    }

    /// The spinner and the busy bar, all on while `Waiting` is.
    fn waits(&self, ui: &mut Ui<'_>) {
        let waiting = Controls::waiting(self.st);
        let spinner = Spinner::new().active(waiting);
        panel(ui, 0, "Spinner: 12, 16, 24, 32 and 48 points", |ui| {
            for (key, size) in (0_u64..).zip([12.0, 16.0, 24.0, 32.0, 48.0]) {
                ui.add(spinner.size(size).key(key));
            }
        });
        panel(ui, 1, "In steps, eight a second", |ui| {
            for (key, size) in (0_u64..).zip([12.0, 16.0, 24.0, 32.0, 48.0]) {
                ui.add(spinner.size(size).stepped().key(key));
            }
        });
        panel(ui, 2, "In text and accent ink, and beside a label", |ui| {
            ui.add(spinner.size(24.0).ink(Token::Text));
            ui.add(spinner.size(24.0).ink(Token::Accent));
            ui.row().gap(8.0).cross(Cross::Center).show(|ui| {
                ui.add(spinner);
                ui.add(Label::text("Loading the list", LABEL));
            });
        });
        panel(ui, 3, "Busy bar", |ui| {
            ui.sized(SizedBox::fixed(Size::new(320.0, 4.0))).show(|ui| {
                ui.add(BusyBar::new().active(waiting));
            });
        });
    }
}

impl Gallery {
    /// The menu buttons, and the last row they picked.
    fn menus(&self, ui: &mut Ui<'_>) {
        let st = self.st;
        let page = ui.state(st);
        let last = *ui.read(&page.picked);
        let pick = Action::new(st, (), picked);
        panel(
            ui,
            4,
            "Menu buttons: Space, Enter, Up or Down opens; type to jump",
            |ui| {
                ui.add(MenuButton::new("Edit", &self.edit, LABEL, pick));
                let some = self.edit.mask(|value| matches!(value, 4 | 7));
                ui.add(MenuButton::new("Two rows", &self.edit, LABEL, pick).enabled(some));
                ui.add(MenuButton::new("Nothing", &self.edit, LABEL, pick).enabled(RowMask::NONE));
                ui.add(MenuButton::new("Sixty rows", &self.long, LABEL, pick).width(140.0));
                let shown = match last {
                    0 => "Picked: nothing yet",
                    1 => "Picked: Undo",
                    2 => "Picked: Redo",
                    3 => "Picked: Cut",
                    4 => "Picked: Copy",
                    5 => "Picked: Paste",
                    6 => "Picked: Delete",
                    7 => "Picked: Select all",
                    _ => "Picked: a row of the sixty",
                };
                ui.add(Label::text(shown, CAPTION).ink(Token::Muted));
            },
        );
    }
}

impl Component for Gallery {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.padding(EdgeInsets::all(20.0)).show(|ui| {
            ui.column().gap(12.0).show(|ui| match self.only {
                Some(Only::Off) => {}
                Some(Only::Spinner) => {
                    ui.add(Spinner::new());
                }
                Some(Only::Stepped) => {
                    ui.add(Spinner::new().stepped());
                }
                Some(Only::Bar) => {
                    ui.add(BusyBar::new());
                }
                None => {
                    self.keys(ui);
                    self.waits(ui);
                    self.menus(ui);
                }
            });
        });
    }
}

/// The build and the build-to-present times kept, in nanoseconds.
type Times = Arc<Mutex<Vec<[u64; 2]>>>;

/// The value at quantile `q` of `times`, in ms; 0 when there are none.
fn quantile(times: &mut [u64], q: f64) -> f64 {
    times.sort_unstable();
    let last = times.len().saturating_sub(1) as f64;
    let at = times.get((last * q).round() as usize);
    at.map_or(0.0, |&ns| ns as f64 / 1e6)
}

/// Count `--only`'s frames for its seconds, print them and end the process:
/// there is no work of an app's to save.
fn count(cx: &mut SetupCx<'_>, only: Only, seconds: u64) {
    let times: Times = Arc::new(Mutex::new(Vec::with_capacity(seconds as usize * 250)));
    let (into, counts) = (Arc::clone(&times), cx.counts());
    let period = Arc::new(AtomicU64::new(0));
    let saw = Arc::clone(&period);
    cx.set_frame_probe(FrameProbe {
        before: Box::new(|_, _, _, _, _| {}),
        after: Box::new(|_, _, _| {}),
        presented: None,
        timings: Some(Box::new(move |frame: &FrameTimings| {
            let took = |to| frame.span_ns(FrameStage::ProduceStart, to).unwrap_or(0);
            saw.store(frame.native_period_ns, Ordering::Relaxed);
            into.lock()
                .expect("the reader lives")
                .push([took(FrameStage::Published), took(FrameStage::PresentCalled)]);
        })),
        paced: None,
    });
    thread::spawn(move || {
        thread::sleep(WARM_UP);
        let read = || {
            let of = [counts.builds(), counts.frames(), counts.staged()];
            (of, counts.upload_waits())
        };
        let (from, waits_from) = read();
        times.lock().expect("the window lives").clear();
        thread::sleep(Duration::from_secs(seconds) - WARM_UP);
        let (to, waits_to) = read();
        let [built, presented, staged] = std::array::from_fn(|i| to[i] - from[i]);
        let times = times.lock().expect("the window lives").clone();
        let mut build_ns: Vec<u64> = times.iter().map(|took| took[0]).collect();
        let mut whole: Vec<u64> = times.iter().map(|took| took[1]).collect();
        // 0 when no frame was built: no display was read.
        let hz = match period.load(Ordering::Relaxed) {
            0 => 0.0,
            ns => 1e9 / ns as f64,
        };
        println!(
            "controls_gallery: only {only:?} {:.1} s | display {hz:.1} Hz \
             | built {built} presented {presented} | staged {staged} waits {} \
             | build p50 {:.2} p99 {:.2} ms | build to present p50 {:.2} p99 {:.2} ms",
            (Duration::from_secs(seconds) - WARM_UP).as_secs_f64(),
            waits_to - waits_from,
            quantile(&mut build_ns, 0.5),
            quantile(&mut build_ns, 0.99),
            quantile(&mut whole, 0.5),
            quantile(&mut whole, 0.99),
        );
        std::process::exit(0);
    });
}

fn main() -> ExitCode {
    let args = match parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("controls_gallery: {error}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let fonts = Arc::new(
        kui_text::FontLibraryBuilder::default()
            .system_fonts(kui_text::SystemFonts::Curated)
            .build(),
    );
    let mut options = showcase::options(fonts);
    "kui: the everyday controls".clone_into(&mut options.title);
    options.size = args
        .only
        .map_or(Size::new(560.0, 520.0), |_| Size::new(360.0, 120.0));
    let opened = run(options, move |cx: &mut SetupCx<'_>| {
        if let Some(only) = args.only {
            count(cx, only, args.seconds);
        }
        let catalog = Catalog::install(cx.lease());
        showcase::follow_system(cx, catalog.themes, catalog.dark, catalog.light);
        catalog
            .themes
            .set_crossfade(cx.lease(), Themes::SCHEME_FADE);
        let st = cx.insert_state(|c| Controls {
            waiting: c.local(true),
            motion: c.local(MotionMode::Full),
            picked: c.local(0),
        });
        catalog.themes.root(Gallery {
            catalog,
            st,
            only: args.only,
            edit: edit_items(),
            long: long_items(),
        })
    });
    match opened {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("controls_gallery: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(args: &[&str]) -> Result<Args, String> {
        parse(args.iter().map(|&arg| arg.to_owned()))
    }

    #[test]
    fn the_arguments_name_one_figure_and_its_seconds() {
        assert_eq!(
            of(&[]),
            Ok(Args {
                only: None,
                seconds: 60
            })
        );
        assert_eq!(
            of(&["--only", "stepped", "--seconds", "10"]),
            Ok(Args {
                only: Some(Only::Stepped),
                seconds: 10
            })
        );
        for bad in [
            &["--only"][..],
            &["--only", "all"],
            &["--seconds", "1"],
            &["--seconds", "x"],
            &["--window", "2"],
        ] {
            assert!(of(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_quantile_of_nothing_is_zero() {
        assert_eq!(quantile(&mut [], 0.99), 0.0);
        assert_eq!(quantile(&mut [3_000_000, 1_000_000, 2_000_000], 0.5), 2.0);
    }
}
