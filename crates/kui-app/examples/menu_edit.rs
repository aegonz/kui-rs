//! A window proof, not an example to keep: the Edit menu's chords reaching
//! a field, Remove greyed while a field has the focus, the beep for a
//! command nothing answers, and Cut, Copy and Paste through the system
//! pasteboard.
//!
//! `cargo build -p kui-app --example menu_edit`, a dev build, so the
//! host's debug lines for each beep, each pasteboard read and write and
//! each search of the menu, with their times, are not compiled out; run
//! the binary from a bundle. It prints `beep timing: on`, `menu search
//! timing: on` and `menu prefilter lines: on` at start: with any `off`,
//! its numbers below cannot be read.
//!
//! The window is empty. Its root has the key focus from the start and
//! takes text, as a field does, so the text view's mode is `Text`. It
//! keeps a field's clipboard rules: Cut and Copy beep with nothing
//! selected or with a password's text (`refused: beep`), else put
//! `menu_edit copy #N` on the pasteboard (`copied ...`); a Paste prints
//! the text it carries. The bar
//! holds the app menu, a Field menu, Edit and Window:
//! - **Field:** Remove (Cmd-Backspace) and Keep (Cmd-K), the control;
//!   Text (Cmd-T) turns the root's text input off and on; Password
//!   (Cmd-P) makes its text a password's and back; Unanswered (Cmd-U)
//!   sends a command the root passes, so the window beeps; Live (Cmd-L),
//!   gated and checkable, which a feed thread flips every 3 s through an
//!   inbox the window owns (stdout `tick N +...ms Live enabled .. checked
//!   ..`: enabled on even ticks, checked on ticks 2 and 3 of every four);
//!   Buy, shown "Buy (B)", a hint with no key equivalent.
//!
//! The root prints each input it takes on stdout, numbered, with the
//! milliseconds since start (the digits 1 to 3 switch the fire arm
//! instead, step 16): `key` (a key that reached the window, down or
//! up, with the text command it carries), `text` (a text input or text
//! command), `command` (a menu's command, with a Paste's text: its bytes
//! and first 24 characters). The modifiers' own key lines
//! (`Named(Super)`, `Named(Shift)`) are not part of any reading. The
//! host's warnings, its debug lines for each beep and each search of the
//! menu the view makes, and the menu prefilter's own debug lines (its
//! switch, walks and activations, from `menu_chords`) go to stderr. A search's line also gives, in
//! microseconds, the key-down's own time to the search's start
//! (`key_to_search`), the view's validations of the menu's items during
//! the search (`validations`, `validate_micros`) and, when the search ran
//! one of the view's actions, the search's start to that action
//! (`search_to_action`), the action's own time (`action_micros`) and its
//! end to the search's return (`action_to_return`), with its selector,
//! what the view decided (`act`) and the item's title. Read, in order:
//! 1. Type `abc`, then Cmd-A, Cmd-C, Cmd-X, Cmd-V, Cmd-Z and Shift-Cmd-Z.
//!    Each chord prints one `command` line (`text command SelectAll` for
//!    Cmd-A) and no `key` line for its letter, down or up, and its Edit
//!    menu title flashes.
//! 2. Cmd-A, then hold Cmd-C for a second and let go of Command first,
//!    then of C: `command Copy` lines, and no `key` line for `c`.
//! 3. Cmd-Delete prints a `key down Named(Backspace)` line with the
//!    field's delete to the line's start as its command, and no
//!    `command App(CommandId(1))`: Remove is greyed while the field has the
//!    focus. Open the Field menu: Remove is greyed, Keep is not. Cmd-K
//!    prints `command App(CommandId(2))`; held for a second, still one.
//! 4. Cmd-T (text off), then Cmd-Delete: `command App(CommandId(1))`, and
//!    Remove is on in the Field menu. Cmd-T again.
//! 5. Cmd-U: a `command App(CommandId(5))` line and a beep, with the
//!    host's `the system beep returned micros=... handed_off=true` line on
//!    stderr (the main thread's part, F-565: under 10 us) and the alert
//!    thread's `the alert sound's call returned micros=...` line (the play
//!    itself, off the main thread). Note the first beep's times and a few
//!    later ones'; then turn on System Settings > Accessibility > Audio >
//!    "Flash the screen when an alert sound occurs" and press Cmd-U again a
//!    few times: the screen flashes with each beep.
//! 6. Cmd-P (password on), then Cmd-C and Cmd-X: a beep each, once for a
//!    held chord, and no `command` line; Cmd-V prints `command Paste` with
//!    the pasteboard's text. Cmd-P again.
//! 7. Type one letter (the field's selection empties), open Edit: Copy is
//!    greyed. Close it, then Cmd-C: `command Copy`, `refused: beep` and a
//!    beep, and no `key` line (the view's offer takes the chord, as Copy
//!    answers yes while offered; the root, as a field, refuses it).
//! 8. Hold Cmd-Left for 2 s: a `key down Named(ArrowLeft)` line per press
//!    and repeat, with its text command, and on stderr one `the menu
//!    prefilter passed a chord by micros=... why=Unheld` line for each and
//!    no search of the menu, by the view or by AppKit after it (no item
//!    holds the chord, and it is a fixed key, so the main menu skips its
//!    own search: F-564), then one `a chord the view declined reached
//!    keyDown: dispatch_micros=... skipped=true` line: the key-down's whole
//!    dispatch. Note the usual `dispatch_micros`, and again with
//!    `KUI_DEV_MENU_PREFILTER=off` set (the view then searches,
//!    `how=Searched`, and so does AppKit after it, `skipped=false`): the
//!    saving is the difference. Cmd-Delete passes by and is skipped too,
//!    with `why=Disabled` (Remove is greyed while the field has the
//!    focus). Cmd-J passes by with `skipped=false`: a letter is never
//!    skipped, AppKit's own search still runs.
//! 9. Globe-F (Fn-F; Ctrl-Cmd-F on macOS versions before it, a chord the
//!    bar keeps reserved) does nothing: this window does not allow full
//!    screen, and the Window menu's full-screen item is greyed (seen in
//!    F-564's window sitting, F-594). Minimize in full screen is not
//!    checked here.
//! 10. Cmd-A, Cmd-C: `command Copy` and `copied "menu_edit copy #N"`,
//!     and on stderr `the pasteboard write returned micros=... bytes=...`.
//!     TextEdit's Cmd-V pastes that text. Then Cmd-V here: `command Paste
//!     text ... bytes "menu_edit copy #N"`, and on stderr `the pasteboard
//!     read returned micros=... bytes=...`. Note the first read's micros
//!     and a few later ones'. Copy in TextEdit, Cmd-V here: note whether
//!     macOS asks to allow pasting from another app (the view reads inside
//!     the Paste's own key or menu action, as AppKit's views do). Cmd-A,
//!     Cmd-X: `copied`, as Copy's.
//! 11. In a terminal, `head -c 1000000 /dev/zero | tr '\0' k | pbcopy`
//!     (1 MB of text), then Cmd-V here: one `command Paste` line with
//!     1000000 bytes, and the read's micros. Hold Cmd-V for a second: one
//!     line per repeat, the window still drawing and taking keys between
//!     them. Note the micros.
//! 12. Copy text in an app that promises it lazily (a range of cells in
//!     Numbers, or text copied on an iPhone or another Mac with Universal
//!     Clipboard), then Cmd-V here: note the read's micros, the main
//!     thread's wait for the providing app.
//! 13. Copy an image (Cmd-C on an open image in Preview), then Cmd-V
//!     here: a beep, no `command` line, and a read with `bytes=0` on
//!     stderr (no text to paste, so the view refuses the Paste before it
//!     sends it).
//! 14. Live and Buy (the window's run-time menu bits, and a hint): after
//!     a tick with `enabled true`, Cmd-L prints `command
//!     App(CommandId(6))`; after one with `enabled false`, a `key down`
//!     line for `l` and no `command` line. Open the Field menu after each
//!     of four ticks: Live is greyed on odd ticks and has a check mark on
//!     ticks 2 and 3 of every four. Open it just after an `enabled true`
//!     tick, keep it open past the next tick, then click Live: no
//!     `command` line (a click on a menu left open across the change sends
//!     nothing). Buy reads "Buy (B)" with no key equivalent beside it; a
//!     click prints `command App(CommandId(7))`, and Cmd-B prints a `key
//!     down` line for `b` and no `command` line.
//! 15. Cmd-M minimizes the window (restore it from the Dock), and Cmd-W
//!     closes it, which ends the run.
//! 16. F-563's no-flash arm (kui-host's `menu_fire`; the window run
//!     follows its own written steps). A
//!     chord the view searches the menu for is fired either by the menu's
//!     own search (`menu`, which flashes the item's menu title) or by the
//!     view's own find of the item, sent by its menu (`item`, which
//!     AppKit's header says highlights it too) or by the application
//!     (`send`, no highlight). `KUI_DEV_MENU_FIRE` sets the arm at start;
//!     typing 1, 2 or 3 with no modifier switches it to `menu`, `item` or
//!     `send` while it runs, with an `arm ...` line on stdout when the arm
//!     changes. Each search line on stderr names its arm (`fire`) and the
//!     key-down's own time (`key_at`). The question: with `send`, does
//!     Cmd-A still flash the Edit title, and does a rapid pair or a held
//!     repeat still wait about 27 ms before its action; with `item`, does
//!     it?

use std::fmt::{self, Write as _};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use kui_app::{WindowOptions, run};
use kui_core::inbox::{Inbox, Never};
use kui_core::input::{Command, Event, Handled, Key, Modifiers, TextEvent};
use kui_core::node::NodeFlags;
use kui_core::phase::{Body, Config, EventCx, Lease, Marks, TextInputCx};
use kui_host::app::menu_fire::{self, Fire};
use kui_types::{
    CheckedBar, Color, CommandId, ImeSnapshotLocal, Item, Menu, NamedKey, Point, Rect, Size,
    Utf16Range, assert_bar,
};

const REMOVE: CommandId = CommandId(1);
const KEEP: CommandId = CommandId(2);
const TEXT: CommandId = CommandId(3);
const PASSWORD: CommandId = CommandId(4);
const UNANSWERED: CommandId = CommandId(5);
const LIVE: CommandId = CommandId(6);
const BUY: CommandId = CommandId(7);

const PRIMARY: kui_types::Modifiers = kui_types::Modifiers::PRIMARY;

/// The app menu, Field, Edit and Window.
const BAR: CheckedBar = assert_bar(&[
    Menu::app(&[]),
    Menu::new(
        "Field",
        &[
            Item::new("Remove", REMOVE).named(NamedKey::Backspace, PRIMARY),
            Item::new("Keep", KEEP).key('k', PRIMARY),
            Item::SEPARATOR,
            Item::new("Text", TEXT).key('t', PRIMARY),
            Item::new("Password", PASSWORD).key('p', PRIMARY),
            Item::new("Unanswered", UNANSWERED).key('u', PRIMARY),
            Item::SEPARATOR,
            Item::new("Live", LIVE)
                .key('l', PRIMARY)
                .gated()
                .checkable(),
            Item::new("Buy", BUY).hint("B"),
        ],
    ),
    Menu::Edit,
    Menu::Window,
]);

/// How often the feed flips Live.
const TICK: Duration = Duration::from_secs(3);

/// The feed's state: when it started, for its lines.
struct Feed {
    start: Instant,
}

/// Tick `n` of the feed, applied as the window ingests it, covered too:
/// Live is enabled on even ticks and checked on the second half of every
/// four.
fn tick(feed: &mut Feed, marks: &mut Marks, n: &mut u32) {
    let enabled = n.is_multiple_of(2);
    let checked = *n / 2 % 2 == 1;
    marks.set_command_enabled(LIVE, enabled);
    marks.set_command_checked(LIVE, checked);
    let ms = feed.start.elapsed().as_secs_f64() * 1000.0;
    println!("tick {n} +{ms:.0}ms Live enabled {enabled} checked {checked}");
}

/// A thread that flips Live every [`TICK`] through an inbox the window
/// owns, until the window closes.
fn feed(lease: &mut Lease<'_>) {
    let (inbox, ticks) = Inbox::new(lease.changes(), 4, Never);
    let st = lease.insert_state(|_| Feed {
        start: Instant::now(),
    });
    lease.own_inbox(inbox, st, tick);
    std::thread::Builder::new()
        .name("menu-edit-feed".to_owned())
        .spawn(move || {
            for n in 1_u32.. {
                std::thread::sleep(TICK);
                if ticks.push(n).is_err() {
                    break;
                }
            }
        })
        .expect("the feed's thread");
}

/// The root's flags with its text input off.
const FLAGS: NodeFlags = NodeFlags::from_bits(NodeFlags::KEYS.bits() | NodeFlags::FOCUSABLE.bits());

/// The window's root: a field with no text of its own, which logs what it
/// takes.
struct Field {
    /// Whether it takes text.
    text: bool,
    /// Whether its text is a password's.
    password: bool,
    /// Whether its one unit is selected, after Select All.
    selected: bool,
    /// Its edit count, for its answer.
    revision: u32,
    /// The log's start.
    start: Instant,
    /// The log's next line number.
    line: u64,
}

impl Field {
    /// Give the root the keys and the text, and focus it.
    fn new(lease: &mut Lease<'_>) -> Self {
        let root = lease.root();
        lease
            .set_flags(root, FLAGS | NodeFlags::TEXT_INPUT)
            .expect("the root's flags");
        lease.focus(Some(root));
        Self {
            text: true,
            password: false,
            selected: false,
            revision: 0,
            start: Instant::now(),
            line: 1,
        }
    }

    fn log(&mut self, what: fmt::Arguments<'_>) {
        let ms = self.start.elapsed().as_secs_f64() * 1000.0;
        println!("#{} +{ms:.0}ms {what}", self.line);
        self.line += 1;
    }

    /// A change to the field's text or selection.
    fn edited(&mut self, selected: bool) {
        self.selected = selected;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Switch the fire arm when `digit` is 1, 2 or 3 (step 16); whether it
    /// was one of them. A digit reaches the root twice, as a key and as the
    /// field's text, so only a change of arm is logged.
    fn arm(&mut self, digit: char) -> bool {
        let fire = match digit {
            '1' => Fire::Menu,
            '2' => Fire::Item,
            '3' => Fire::Send,
            _ => return false,
        };
        if menu_fire::fire() != fire {
            let took = menu_fire::set_fire(fire);
            self.log(format_args!("arm {} switched {took}", fire.name()));
        }
        true
    }
}

/// The one character `text` holds, if it holds one.
fn one_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// `modifiers` as `shift+ctrl+alt+cmd`, or `-`.
fn mods(modifiers: Modifiers) -> String {
    let names = [
        (Modifiers::SHIFT, "shift"),
        (Modifiers::CONTROL, "ctrl"),
        (Modifiers::ALT, "alt"),
        (Modifiers::SUPER, "cmd"),
    ];
    let held: Vec<&str> = names
        .into_iter()
        .filter(|&(bit, _)| modifiers.contains(bit))
        .map(|(_, name)| name)
        .collect();
    if held.is_empty() {
        "-".to_owned()
    } else {
        held.join("+")
    }
}

impl Body for Field {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match *event {
            Event::Key {
                key: Key::Character(digit),
                pressed: true,
                modifiers,
                ..
            } if modifiers.is_empty() && self.arm(digit) => {}
            Event::Key {
                key,
                pressed,
                repeat,
                modifiers,
                command,
                ..
            } => {
                let way = if pressed { "down" } else { "up" };
                self.log(format_args!(
                    "key {way} {key:?} mods {} repeat {repeat} command {command:?}",
                    mods(modifiers)
                ));
            }
            Event::Text(input) => match input {
                TextEvent::Insert { text, .. } if one_char(text).is_some_and(|c| self.arm(c)) => {}
                TextEvent::Insert { text, .. } => {
                    self.log(format_args!("text insert {text:?}"));
                    self.edited(false);
                }
                TextEvent::Mark { text, .. } => self.log(format_args!("text mark {text:?}")),
                TextEvent::Unmark => self.log(format_args!("text unmark")),
                TextEvent::Command(command) => {
                    self.log(format_args!("text command {command:?}"));
                    self.edited(matches!(command, kui_types::TextCommand::SelectAll));
                }
            },
            Event::Command {
                command,
                text,
                repeat,
            } => {
                let held = if repeat { " (repeat)" } else { "" };
                if text.is_empty() {
                    self.log(format_args!("command {command:?}{held}"));
                } else {
                    let start: String = text.chars().take(24).collect();
                    self.log(format_args!(
                        "command {command:?}{held} text {} bytes {start:?}",
                        text.len()
                    ));
                }
                match command {
                    // A field's rules: nothing to copy with nothing
                    // selected or a password's text, so it beeps (on the
                    // press, not a held chord's repeats); it handles the
                    // command all the same.
                    Command::Cut | Command::Copy if !self.selected || self.password => {
                        if !repeat {
                            cx.lease().beep();
                            self.log(format_args!("refused: beep"));
                        }
                    }
                    Command::Cut | Command::Copy => {
                        let copied = format!("menu_edit copy #{}", self.line);
                        cx.lease().write_clipboard(&copied);
                        self.log(format_args!("copied {copied:?}"));
                        if command == Command::Cut {
                            self.edited(false);
                        }
                    }
                    Command::Paste => self.edited(false),
                    Command::App(TEXT) => {
                        self.text = !self.text;
                        let flags = if self.text {
                            FLAGS | NodeFlags::TEXT_INPUT
                        } else {
                            FLAGS
                        };
                        let node = cx.node();
                        cx.lease().set_flags(node, flags).expect("the root's flags");
                        let on = if self.text { "on" } else { "off" };
                        self.log(format_args!("text input {on}"));
                    }
                    Command::App(PASSWORD) => {
                        self.password = !self.password;
                        self.edited(false);
                        let on = if self.password { "on" } else { "off" };
                        self.log(format_args!("password {on}"));
                    }
                    // Passed on: no node handles it, so the window beeps.
                    Command::App(UNANSWERED) => return Handled::No,
                    _ => {}
                }
            }
            Event::FocusGained { by, visible } => {
                self.log(format_args!("focus gained by {by:?} visible {visible}"));
            }
            Event::FocusLost => self.log(format_args!("focus lost")),
            _ => return Handled::No,
        }
        Handled::Yes
    }

    /// One unit of text, selected after Select All, a password's while
    /// Password is on.
    fn text_input(&self, cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
        let caret = Rect::new(Point::new(0.0, 0.0), Size::new(1.0, cx.size().height));
        let mut answer = ImeSnapshotLocal {
            utf16_len: 1,
            selected: if self.selected {
                Utf16Range::new(0, 1)
            } else {
                Utf16Range::empty(1)
            },
            revision: self.revision,
            secure: self.password,
            ..ImeSnapshotLocal::empty(caret)
        };
        if self.password {
            answer = answer.hide();
        }
        Some(answer)
    }
}

/// The host's warnings and errors, and the debug lines of its beep (the
/// main thread's part and the alert thread's play), its text view (each
/// search of the menu) and the menu prefilter (`menu_chords`: its switch,
/// walks and activations), on stderr.
struct Stderr;

/// An event's fields as ` message key=value`.
struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        let _ = if field.name() == "message" {
            write!(self.0, " {value:?}")
        } else {
            write!(self.0, " {}={value:?}", field.name())
        };
    }
}

impl tracing::Subscriber for Stderr {
    /// Events, and the hints the host's timed calls ask with
    /// `tracing::enabled!` before they read a clock (a hint's metadata is
    /// neither a span's nor an event's): anything but a span.
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        !metadata.is_span()
            && (*metadata.level() <= tracing::Level::WARN
                || metadata.target().ends_with("host_calls")
                || metadata.target().ends_with("::alert")
                || metadata.target().ends_with("text_view")
                || metadata.target().starts_with("kui_host::app::menu_chords")
                || metadata.target().starts_with("kui_host::app::menu_fire"))
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        let metadata = event.metadata();
        eprintln!("{} {}:{}", metadata.level(), metadata.target(), fields.0);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

fn main() -> ExitCode {
    let _ = tracing::subscriber::set_global_default(Stderr);
    println!("menu_edit: pid {}", std::process::id());
    let on = |armed: bool| if armed { "on" } else { "off" };
    let beep = tracing::enabled!(target: "kui_host::app::host_calls", tracing::Level::DEBUG);
    let search = tracing::enabled!(target: "kui_host::window::text_view", tracing::Level::DEBUG);
    // The prefilter's lines come from submodules of `menu_chords`: the
    // switch's from `switch`, the walks' and activations' from `mac`.
    let prefilter = tracing::enabled!(target: "kui_host::app::menu_chords::switch", tracing::Level::DEBUG)
        && tracing::enabled!(target: "kui_host::app::menu_chords::mac", tracing::Level::DEBUG);
    println!("beep timing: {}", on(beep));
    println!("menu search timing: {}", on(search));
    println!("menu prefilter lines: {}", on(prefilter));
    // The fire switch (step 16): whether the host's switch takes an arm (a
    // dev build's does; the switch reads `KUI_DEV_MENU_FIRE` here, `menu`
    // when unset), and the arm at start.
    let arm = menu_fire::fire();
    println!("menu fire switch: {}", on(menu_fire::set_fire(arm)));
    println!("menu fire arm: {}", arm.name());
    let options = WindowOptions {
        title: "kui: menu edit".to_owned(),
        size: Size::new(480.0, 240.0),
        background: Color::rgb(24, 24, 28),
        config: Config {
            menu_bar: &BAR,
            ..Config::default()
        },
        ..WindowOptions::default()
    };
    match run(options, |lease| {
        feed(lease);
        Field::new(lease)
    }) {
        Ok(()) => {
            println!("menu_edit: closed");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("menu_edit: {error}");
            ExitCode::FAILURE
        }
    }
}
