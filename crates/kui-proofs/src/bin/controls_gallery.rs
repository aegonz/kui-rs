//! The everyday controls in one window, a panel each, to look at: in both
//! themes, light and dark, and with motion reduced. It judges nothing and
//! runs until its window closes.
//!
//! The panels: the waits (spinner and busy bar), and the menu buttons (a
//! menu with shortcuts and a heading, one whose rows can mostly not be
//! picked, one with nothing to pick, and a 60-row one cut by the window).
//!
//! Its request panel shows a list a scripted server answers: in 0.7 s,
//! every third request failing. Its keys refresh the list, take the link
//! offline and back, and stop the service, so each of the presenter's
//! states can be seen: the loading rows, the status line, Retry, the
//! offline and stopped lines.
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

use std::fmt;
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kui_app::{FrameProbe, SetupCx, run};
use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::layout::{Cross, EdgeInsets, SizedBox};
use kui_core::phase::{Action, ActionCx, Lease, Marks, StateId, Untracked};
use kui_core::remote::{Reach, Remote, Reply};
use kui_frame::timings::{FrameStage, FrameTimings};
use kui_text::StyleId;
use kui_tokio::{Call, Scope, Serve};
use kui_types::{Modifiers, NamedKey, Shortcut, ShortcutKey, Size};
use kui_widgets::menu::{MenuButton, MenuItem, MenuItems, RowMask};
use kui_widgets::{
    BusyBar, Button, Component, Elevation, Label, Lay, Loading, OnToggle, Request, RequestView,
    Spinner, Themes, Toggle, Token, Ui,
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

/// The scripted server's list.
type Names = Vec<&'static str>;

/// The scripted server's own failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Busy;

impl fmt::Display for Busy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the server is busy")
    }
}

/// How long the scripted server takes to answer.
const ANSWER_IN: Duration = Duration::from_millis(700);
/// Every this many requests, the scripted server fails one.
const FAIL_EVERY: u32 = 3;
/// What it answers.
const NAMES: [&str; 4] = ["First item", "Second item", "Third item", "Fourth item"];

kui_core::state! {
    /// The request panel: a list a scripted server answers, the link's
    /// reach its keys set, and the time of the last answer.
    struct Story {
        names: Local<Remote<Names, Busy>>,
        link: Local<Reach>,
        updated_at: Local<String>,
        call: Untracked<Call<(), Names, Busy>>,
        tasks: Untracked<Scope>,
        opened: Untracked<Instant>,
    }
}

/// A refresh, and Retry: a read, so a stopped service fails at once.
fn reload(story: &mut Story, marks: &mut Marks) {
    let _ = story
        .call
        .get_mut()
        .start_or_fail(&mut story.names, marks, ());
}

/// The link drops, or comes back and reloads, as an app's own handler does.
fn offline(story: &mut Story, marks: &mut Marks) {
    let next = match *story.link.current() {
        Reach::Stopped => return,
        Reach::Offline => Reach::Live,
        _ => Reach::Offline,
    };
    story.link.set(marks, next);
    if next == Reach::Live {
        reload(story, marks);
    }
}

/// The service stops: its task ends, and the link says so.
fn stop(story: &mut Story, marks: &mut Marks) {
    story.tasks.get_mut().cancel();
    story.link.set(marks, Reach::Stopped);
}

/// A reply lands: the list, and the time it was loaded, as minutes and
/// seconds since the window opened.
fn answered(story: &mut Story, marks: &mut Marks, reply: &mut Reply<Names, Busy>) {
    if !reply.apply(&mut story.names, marks) {
        return;
    }
    let loaded = (story.names).edit_if(marks, |names| {
        (matches!(names, Remote::Ready { .. }), false)
    });
    if loaded {
        let seconds = story.opened.get_mut().elapsed().as_secs();
        let at = format!("{}:{:02}", seconds / 60, seconds % 60);
        story.updated_at.set(marks, at);
    }
}

/// The request panel's state, its call and the scripted server's task.
fn story(cx: &mut SetupCx<'_>, runtime: &tokio::runtime::Handle) -> StateId<Story> {
    let (call, replies, server) = kui_tokio::call(cx.changes());
    let mut tasks = Scope::new(runtime);
    let opts = Serve::default().timeout(Duration::from_secs(3));
    tasks
        .spawn(move |cancel| {
            let mut asked = 0_u32;
            server.serve(cancel, opts, move |()| {
                asked += 1;
                let fails = asked.is_multiple_of(FAIL_EVERY);
                async move {
                    tokio::time::sleep(ANSWER_IN).await;
                    if fails { Err(Busy) } else { Ok(NAMES.to_vec()) }
                }
            })
        })
        .expect("an open scope");
    let st = cx.insert_state(|c| Story {
        names: c.local(Remote::Idle),
        link: c.local(Reach::Live),
        updated_at: c.local(String::new()),
        call: Untracked::new(call),
        tasks: Untracked::new(tasks),
        opened: Untracked::new(Instant::now()),
    });
    cx.own_inbox(replies, st, answered);
    let _ = cx.update(st, reload);
    st
}

/// The scripted server's list, a label a name.
#[derive(PartialEq)]
struct List;

impl RequestView<Names> for List {
    fn view(&self, ui: &mut Ui<'_>, names: &Names) {
        ui.column().gap(4.0).show(|ui| {
            for (key, name) in (0_u64..).zip(names) {
                ui.add(Label::text(*name, LABEL).key(key));
            }
        });
    }
}

#[derive(PartialEq)]
struct Gallery {
    catalog: Catalog,
    st: StateId<Controls>,
    shows: Shows,
    edit: MenuItems<u32>,
    long: MenuItems<u32>,
}

/// What the window holds.
#[derive(PartialEq)]
enum Shows {
    /// The one figure `--only` names, and nothing else: no request, no
    /// server.
    Only(Only),
    /// Every panel, the request's answered by its scripted server.
    All(StateId<Story>),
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

    /// A request a scripted server answers, and its keys.
    fn request(ui: &mut Ui<'_>, st: StateId<Story>) {
        let reach = *ui.read(&ui.state(st).link);
        panel(
            ui,
            8,
            "Request: answers in 0.7 s; every third fails",
            |ui| {
                ui.sized(SizedBox::fixed(Size::new(260.0, 150.0)))
                    .show(|ui| {
                        ui.add(
                            Request::of(Story::names(st), List, LABEL)
                                .retry(Action::on(st, reload))
                                .reach(Story::link(st))
                                .updated(Story::updated_at(st))
                                .loading(Loading::Rows(4)),
                        );
                    });
                ui.column().gap(6.0).show(|ui| {
                    ui.add(Button::labeled("Refresh", LABEL, Action::on(st, reload)));
                    let down = reach == Reach::Offline;
                    let toggle = Toggle::labeled(down, "Offline", LABEL, Action::on(st, offline));
                    ui.add(toggle.enabled(reach != Reach::Stopped));
                    let stop = Button::labeled("Stop the service", LABEL, Action::on(st, stop));
                    ui.add(stop.enabled(reach != Reach::Stopped));
                });
            },
        );
    }
}

impl Component for Gallery {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.padding(EdgeInsets::all(20.0)).show(|ui| {
            ui.column().gap(12.0).show(|ui| match self.shows {
                Shows::Only(Only::Off) => {}
                Shows::Only(Only::Spinner) => {
                    ui.add(Spinner::new());
                }
                Shows::Only(Only::Stepped) => {
                    ui.add(Spinner::new().stepped());
                }
                Shows::Only(Only::Bar) => {
                    ui.add(BusyBar::new());
                }
                Shows::All(story) => {
                    self.keys(ui);
                    // Two columns, so the window holds every panel at once.
                    ui.row().gap(12.0).show(|ui| {
                        ui.column().gap(12.0).show(|ui| {
                            self.waits(ui);
                            self.menus(ui);
                        });
                        ui.column().gap(12.0).show(|ui| Self::request(ui, story));
                    });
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
    // About 1,140 by 580 points by the panels' own numbers (the menu
    // buttons' row the widest, the left column the tallest), with room for
    // text that measures larger.
    options.size = args
        .only
        .map_or(Size::new(1200.0, 720.0), |_| Size::new(360.0, 120.0));
    // The scripted server's runtime: one worker, with a clock. None with
    // `--only`: the window at rest stays at rest, with no thread beside it.
    let runtime = args.only.is_none().then(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .on_thread_start(kui_tokio::worker_start)
            .enable_time()
            .build()
            .expect("a runtime")
    });
    let handle = runtime.as_ref().map(|runtime| runtime.handle().clone());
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
        let shows = match (args.only, &handle) {
            (Some(only), _) => Shows::Only(only),
            (None, Some(handle)) => Shows::All(story(cx, handle)),
            (None, None) => unreachable!("a runtime is made with no --only"),
        };
        catalog.themes.root(Gallery {
            catalog,
            st,
            shows,
            edit: edit_items(),
            long: long_items(),
        })
    });
    drop(runtime);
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
