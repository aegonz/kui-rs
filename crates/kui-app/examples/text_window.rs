//! A window for checking the text view by hand: clicks, keys in and out of
//! text mode, full screen, and the cursor.
//!
//! `cargo build -p kui-app --release --example text_window`
//!
//! One root body is the whole scene: a field across the top, a mode button
//! and a click button under it. The root has the key focus from the start
//! and takes text (`NodeFlags::TEXT_INPUT`), so the host routes keys
//! through the text system: a typed letter arrives as `text Insert`. A down
//! on the mode button turns the root's text input off or on; with it off, a
//! typed letter arrives as a whole `key` with its text. A down on the click
//! button counts a click and swaps its colour. The cursor is a text cursor
//! over the field and a pointing hand over the buttons.
//!
//! Every input the root takes is a line on stdout, numbered, with the
//! milliseconds since start. The host's warnings and errors go to stderr
//! (a release build compiles out the rest).
//!
//! The scene paints its parts as quads in points (`PaintCx::fill_rect`),
//! which the window's root row scales to device pixels, at fixed places,
//! so a full-screen window shows the scene in its top-left corner on the
//! background.

use std::cell::Cell;
use std::fmt::{self, Write as _};
use std::process::ExitCode;
use std::time::Instant;

use kui_app::{WindowOptions, run};
use kui_core::cells::Local;
use kui_core::input::{CursorIcon, Event, Handled, Modifiers, TextEvent};
use kui_core::node::NodeFlags;
use kui_core::phase::{Body, CursorCx, EventCx, Lease, PaintCx, Rd, StateId, lane};
use kui_records::Paint;
use kui_types::{Color, Point, Size};

/// The field, in points: left, top, right, bottom.
const FIELD: [f32; 4] = [40.0, 40.0, 600.0, 120.0];
/// The mode button.
const MODE: [f32; 4] = [40.0, 160.0, 240.0, 220.0];
/// The click button.
const CLICK: [f32; 4] = [280.0, 160.0, 480.0, 220.0];
/// The root's flags with its text input off.
const FLAGS: NodeFlags = NodeFlags::from_bits(
    NodeFlags::POINTER.bits()
        | NodeFlags::KEYS.bits()
        | NodeFlags::FOCUSABLE.bits()
        | NodeFlags::CURSOR.bits(),
);

kui_core::state! {
    /// What the scene shows: the clicks, and whether the root takes text.
    pub struct Scene {
        clicks: Local<u32>,
        text: Local<bool>,
    }
}

/// A part of the scene under a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Field,
    Mode,
    Click,
    None,
}

impl Part {
    fn at(at: Point) -> Self {
        let inside = |[left, top, right, bottom]: [f32; 4]| {
            (left..right).contains(&at.x) && (top..bottom).contains(&at.y)
        };
        if inside(FIELD) {
            Self::Field
        } else if inside(MODE) {
            Self::Mode
        } else if inside(CLICK) {
            Self::Click
        } else {
            Self::None
        }
    }
}

/// The scene's root body.
pub struct TextWindow {
    /// The scene's cell.
    scene: StateId<Scene>,
    /// The log's start.
    start: Instant,
    /// The log's next line number.
    line: Cell<u64>,
    /// The cursor last answered, logged when it changes.
    cursor: Cell<Option<CursorIcon>>,
}

impl TextWindow {
    /// Give the scene its cell, give the root the pointer, the keys and the
    /// text, and focus it.
    fn new(lease: &mut Lease<'_>) -> Self {
        let scene = lease.insert_state(|cx| Scene {
            clicks: cx.local(0),
            text: cx.local(true),
        });
        let root = lease.root();
        lease
            .set_flags(root, FLAGS | NodeFlags::TEXT_INPUT)
            .expect("the root's flags");
        lease.focus(Some(root));
        Self {
            scene,
            start: Instant::now(),
            line: Cell::new(1),
            cursor: Cell::new(None),
        }
    }

    fn log(&self, what: fmt::Arguments<'_>) {
        let line = self.line.replace(self.line.get() + 1);
        let ms = self.start.elapsed().as_secs_f64() * 1000.0;
        println!("#{line} +{ms:.0}ms {what}");
    }
}

/// `modifiers` as `shift+ctrl+alt+cmd`, or `-`.
fn mods(modifiers: Modifiers) -> String {
    let mut out = String::new();
    for (bit, name) in [
        (Modifiers::SHIFT, "shift"),
        (Modifiers::CONTROL, "ctrl"),
        (Modifiers::ALT, "alt"),
        (Modifiers::SUPER, "cmd"),
    ] {
        if modifiers.contains(bit) {
            if !out.is_empty() {
                out.push('+');
            }
            out.push_str(name);
        }
    }
    if out.is_empty() {
        out.push('-');
    }
    out
}

impl Body for TextWindow {
    /// The scene, again whenever the clicks or the mode changed.
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let scene = rd.state(self.scene);
        let (clicks, text) = (*rd.local(&scene.clicks), *rd.local(&scene.text));
        let field = if text {
            Color::rgb(40, 120, 110)
        } else {
            Color::rgb(90, 90, 96)
        };
        let click = if clicks % 2 == 0 {
            Color::rgb(70, 130, 230)
        } else {
            Color::rgb(170, 80, 200)
        };
        cx.fill_rect(FIELD, Paint::Literal(field));
        cx.fill_rect(MODE, Paint::Literal(Color::rgb(220, 150, 50)));
        cx.fill_rect(CLICK, Paint::Literal(click));
    }

    /// Log the input; a down on the mode button turns the text input off
    /// or on, and one on the click button counts a click.
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let st = self.scene;
        match *event {
            Event::Down { button, at, .. } => {
                let part = Part::at(at);
                let size = cx.size();
                self.log(format_args!(
                    "down {button:?} at ({:.0}, {:.0}) on {part:?}, root {:.0}x{:.0}",
                    at.x, at.y, size.width, size.height,
                ));
                match part {
                    Part::Click => {
                        let clicks = cx.update(st, |scene, marks| {
                            scene.clicks.edit(marks, |clicks| {
                                *clicks += 1;
                                *clicks
                            })
                        });
                        self.log(format_args!("clicks {}", clicks.unwrap_or(0)));
                    }
                    Part::Mode => {
                        let text = cx
                            .update(st, |scene, marks| {
                                scene.text.edit(marks, |text| {
                                    *text = !*text;
                                    *text
                                })
                            })
                            .unwrap_or(true);
                        let node = cx.node();
                        let flags = if text {
                            FLAGS | NodeFlags::TEXT_INPUT
                        } else {
                            FLAGS
                        };
                        cx.lease().set_flags(node, flags).expect("the root's flags");
                        self.log(format_args!(
                            "mode text {}",
                            if text { "on" } else { "off" }
                        ));
                    }
                    Part::Field | Part::None => {}
                }
            }
            Event::Click { button, count, .. } => {
                self.log(format_args!("click {button:?} count {count}"));
            }
            Event::Key {
                key,
                pressed,
                repeat,
                modifiers,
                text,
                command,
            } => {
                self.log(format_args!(
                    "key {} {key:?} mods {} repeat {repeat} text {text:?} command {command:?}",
                    if pressed { "down" } else { "up" },
                    mods(modifiers),
                ));
            }
            Event::Text(input) => match input {
                TextEvent::Insert { text, replace } => {
                    self.log(format_args!("text Insert {text:?} replace {replace:?}"));
                }
                TextEvent::Mark {
                    text,
                    selected,
                    replace,
                } => self.log(format_args!(
                    "text Mark {text:?} selected {}..{} replace {replace:?}",
                    selected.start, selected.end
                )),
                TextEvent::Unmark => self.log(format_args!("text Unmark")),
                TextEvent::Command(command) => {
                    self.log(format_args!("text Command {command:?}"));
                }
            },
            Event::FocusGained { by, visible } => {
                self.log(format_args!("focus gained by {by:?} visible {visible}"));
            }
            Event::FocusLost => self.log(format_args!("focus lost")),
            Event::Cancel => self.log(format_args!("cancel")),
            _ => return Handled::No,
        }
        Handled::Yes
    }

    /// A text cursor over the field, a pointing hand over the buttons.
    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let icon = match Part::at(cx.local()) {
            Part::Field => Some(CursorIcon::Text),
            Part::Mode | Part::Click => Some(CursorIcon::Pointer),
            Part::None => None,
        };
        if self.cursor.replace(icon) != icon {
            self.log(format_args!("cursor {:?}", icon.unwrap_or_default()));
        }
        icon
    }
}

/// The host's warnings and errors on stderr.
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
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.is_event()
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
    println!("text_window: pid {}", std::process::id());
    let options = WindowOptions {
        title: "kui: text window".to_owned(),
        size: Size::new(640.0, 260.0),
        resizable: true,
        background: Color::rgb(24, 24, 28),
        ..WindowOptions::default()
    };
    let opened = run(options, |cx| TextWindow::new(cx));
    match opened {
        Ok(()) => {
            println!("text_window: closed");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("text_window: {error}");
            ExitCode::FAILURE
        }
    }
}
