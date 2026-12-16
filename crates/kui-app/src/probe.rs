//! The placement probe (`probe-placement`).
//!
//! Lines with clock reads around the session's read, its placement's apply
//! and each capture, the save thread's pull, the window's events and the
//! exit flush, for the window run that checks the session's limits (design
//! 1.12 §3.7; `examples/session_probe.rs`).
//!
//! Never on by default: without the feature no probe point is compiled
//! (the crate's `probe!` lines expand to nothing). With it, lines are
//! written only when `KUI_PROBE_LOG` names a file, which is opened once and
//! appended to; otherwise each probe point costs its clock reads and one
//! check.
//!
//! A line is `t_us=<µs since the probe's first use> thread=<name> <text>`.
//! It is formatted on the thread that writes it (after the span it
//! measures) and handed to a writer thread of the probe's own, so no probe
//! point waits for a file, under a lock or not.

use std::fmt;
use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// The probe's clock starts at its first use in the process.
static EPOCH: OnceLock<Instant> = OnceLock::new();

/// The writer thread's channel, when `KUI_PROBE_LOG` names a file that
/// opened.
static SINK: OnceLock<Option<Mutex<Sender<Message>>>> = OnceLock::new();

/// The window's first frame presented (`Notice::FirstFrame` reached the
/// main thread): window events are marked before or after it.
static FIRST_FRAME: AtomicBool = AtomicBool::new(false);

enum Message {
    Line(String),
    /// Every line sent before this one is written: answer.
    Flush(SyncSender<()>),
}

fn sink() -> Option<&'static Mutex<Sender<Message>>> {
    SINK.get_or_init(|| open(&std::env::var_os("KUI_PROBE_LOG")?))
        .as_ref()
}

/// The channel to a new writer thread that appends to `path`.
fn open(path: &std::ffi::OsStr) -> Option<Mutex<Sender<Message>>> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    let (tx, rx) = mpsc::channel::<Message>();
    std::thread::Builder::new()
        .name("kui-probe".to_owned())
        .spawn(move || {
            for message in rx {
                match message {
                    Message::Line(line) => {
                        let _ = file.write_all(line.as_bytes());
                    }
                    Message::Flush(done) => {
                        let _ = file.flush();
                        let _ = done.send(());
                    }
                }
            }
        })
        .ok()?;
    Some(Mutex::new(tx))
}

/// The probe's clock: when it started.
pub fn epoch() -> Instant {
    *EPOCH.get_or_init(Instant::now)
}

/// Whether lines are written (`KUI_PROBE_LOG` names a file that opened).
pub fn on() -> bool {
    sink().is_some()
}

/// Writes one line, if lines are written.
pub fn line(text: fmt::Arguments<'_>) {
    let t_us = epoch().elapsed().as_micros();
    if let Some(sink) = sink() {
        send(sink, t_us, text);
    }
}

fn send(sink: &Mutex<Sender<Message>>, t_us: u128, text: fmt::Arguments<'_>) {
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("?");
    let line = format!("t_us={t_us} thread={name} {text}\n");
    let _ = sink
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .send(Message::Line(line));
}

/// Waits, at most `within`, until every line sent so far is written: call
/// it before the process ends.
pub fn flush(within: Duration) {
    if let Some(sink) = sink() {
        wait_written(sink, within);
    }
}

fn wait_written(sink: &Mutex<Sender<Message>>, within: Duration) {
    let (done, written) = mpsc::sync_channel(1);
    let sent = sink
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .send(Message::Flush(done));
    if sent.is_ok() {
        let _ = written.recv_timeout(within);
    }
}

/// The calling thread's QoS class, as `pthread_get_qos_class_np` reads it.
pub fn qos() -> &'static str {
    if kui_frame::qos::current_thread_is_user_interactive() {
        "user-interactive"
    } else if kui_frame::qos::current_thread_is_user_initiated() {
        "user-initiated"
    } else {
        "other"
    }
}

/// The first frame presented: the main thread at `Notice::FirstFrame`.
pub(crate) fn set_first_frame() {
    FIRST_FRAME.store(true, Ordering::Relaxed);
}

/// Whether the first frame presented.
pub fn first_frame() -> bool {
    FIRST_FRAME.load(Ordering::Relaxed)
}

/// A window event the reads count (placement, keyboard, cover, close),
/// marked before or after the first frame; others write nothing.
pub(crate) fn window_event(event: &winit::event::WindowEvent) {
    use winit::event::WindowEvent;
    if !on() {
        return;
    }
    let name = match event {
        WindowEvent::Moved(_) => "Moved",
        WindowEvent::Resized(_) => "Resized",
        WindowEvent::ScaleFactorChanged { .. } => "ScaleFactorChanged",
        WindowEvent::Focused(true) => "Focused(true)",
        WindowEvent::Focused(false) => "Focused(false)",
        WindowEvent::Occluded(true) => "Occluded(true)",
        WindowEvent::Occluded(false) => "Occluded(false)",
        WindowEvent::CloseRequested => "CloseRequested",
        WindowEvent::Destroyed => "Destroyed",
        _ => return,
    };
    let value = match event {
        WindowEvent::Moved(at) => format!(" x={} y={}", at.x, at.y),
        WindowEvent::Resized(size) => format!(" w={} h={}", size.width, size.height),
        WindowEvent::ScaleFactorChanged { scale_factor, .. } => format!(" scale={scale_factor}"),
        _ => String::new(),
    };
    line(format_args!(
        "winit {name}{value} first_frame={}",
        first_frame()
    ));
}

/// The screens as a line: id, whole frame, visible frame, scale, main.
/// Never their names or serials.
pub(crate) fn screens(list: &[kui_host::window::placement::HostScreen]) -> String {
    let mut text = String::new();
    for screen in list {
        let (f, v) = (screen.frame, screen.visible);
        let _ = write!(
            text,
            " [id={} frame={},{},{},{} visible={},{},{},{} scale={} main={}]",
            screen.id, f.x, f.y, f.w, f.h, v.x, v.y, v.w, v.h, screen.scale, screen.main,
        );
    }
    text
}

/// The sub-spans of one span, as ` <name>_ns=<ns>` words: each
/// [`Laps::lap`] is the time from the last one (or the start) to it. A
/// lap's own formatting is in none of them (the next starts after it); the
/// whole span, read apart, holds it.
#[derive(Debug)]
pub(crate) struct Laps {
    at: Instant,
    text: String,
}

impl Laps {
    pub(crate) fn start() -> Self {
        Self {
            at: Instant::now(),
            text: String::new(),
        }
    }

    /// Nothing while no lines are written.
    pub(crate) fn lap(&mut self, name: &str) {
        if !on() {
            return;
        }
        let ns = self.at.elapsed().as_nanos();
        let _ = write!(self.text, " {name}_ns={ns}");
        self.at = Instant::now();
    }
}

impl fmt::Display for Laps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// A frame as `x,y,w,h`.
pub(crate) fn frame(frame: kui_host::window::placement::Frame) -> String {
    format!("{},{},{},{}", frame.x, frame.y, frame.w, frame.h)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kui_host::window::placement::{Frame, HostScreen};

    use super::{open, screens, send, wait_written};

    /// Lines from several threads reach the file whole, each thread's in
    /// its order, and a flush returns once all of them are there.
    #[test]
    fn lines_are_written_whole_and_flushed() {
        let path = std::env::temp_dir().join(format!("kui-probe-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let sink = open(path.as_os_str()).expect("the probe's file");
        std::thread::scope(|scope| {
            for thread in 0..4 {
                let sink = &sink;
                std::thread::Builder::new()
                    .name(format!("writer-{thread}"))
                    .spawn_scoped(scope, move || {
                        for n in 0..50 {
                            send(sink, n, format_args!("n={n} of={thread}"));
                        }
                    })
                    .expect("a thread");
            }
        });
        wait_written(&sink, Duration::from_secs(5));
        let text = std::fs::read_to_string(&path).expect("written");
        let _ = std::fs::remove_file(&path);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 200, "every line, at the flush");
        for thread in 0..4 {
            let own: Vec<String> = (lines.iter())
                .filter(|line| line.contains(&format!("thread=writer-{thread} ")))
                .map(|line| (*line).to_owned())
                .collect();
            let want: Vec<String> = (0..50)
                .map(|n| format!("t_us={n} thread=writer-{thread} n={n} of={thread}"))
                .collect();
            assert_eq!(own, want);
        }
    }

    /// The screens' line says where each is and how dense, never what it
    /// is called or its serial number.
    #[test]
    fn a_screens_line_names_no_display() {
        let screen = HostScreen {
            id: 7,
            uuid: Some("UUID-OF-THE-PANEL".to_owned()),
            vendor: 1552,
            model: 41_234,
            serial: 987_654,
            name: "Studio Panel".to_owned(),
            scale: 2.0,
            frame: Frame::new(0.0, 0.0, 1512.0, 982.0),
            visible: Frame::new(0.0, 33.0, 1512.0, 949.0),
            main: true,
        };
        let line = screens(&[screen]);
        assert_eq!(
            line,
            " [id=7 frame=0,0,1512,982 visible=0,33,1512,949 scale=2 main=true]"
        );
        for private in ["Studio", "UUID", "1552", "41234", "987654"] {
            assert!(!line.contains(private), "{private} in {line}");
        }
    }
}
