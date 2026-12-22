//! The app event route's real-bundle check (host-seam note §4 (d)): a
//! window whose owner handler writes every app event it receives, with its
//! time and the window's frame count, to a record file.
//!
//! Bundle it with the dev bundle tool; the example claims the `kuiproof`
//! URL scheme and CSV files (`[package.metadata.kui.bundle.examples.url_echo]`
//! in kui-proofs' `Cargo.toml`), as `dev.kui.proofs.url-echo`:
//!
//! ```text
//! cargo kui-bundle -p kui-proofs --example url_echo --release
//! ```
//!
//! The record is `url_echo.record.txt` beside the `.app` (beside the
//! executable outside a bundle), or the file `KUI_URL_ECHO_RECORD` names.
//! It is appended to, one line per step: `t_ms` (since the process
//! started), `unix_ms`, `frames` (the window's presents so far) and what
//! happened: `start pid=<pid>`, `setup`, `url=<url>`, `files=<n> <path>..`,
//! `close`. A link is written as received: the proof's links carry nothing
//! secret.
//!
//! `kuiproof://open-self` makes the app open `kuiproof://self` through the
//! host seam's open URL (`OpenUrl::any`), which macOS sends back to it.
//! Quit with the menu, ⌘Q, or `kill -TERM <pid>` (the pid is on the
//! record's `start` line): each takes the app's quit route.
//!
//! **The checks** (window runs, announced first, screen unlocked; the
//! manager runs them). Each names the built bundle, so LaunchServices
//! cannot pick another worktree's copy that claims the same scheme:
//! 1. **Running:** start the app (`open -a <bundle>`), then
//!    `open -a <bundle> 'kuiproof://ping?n=1'`: the record holds that URL
//!    exactly once.
//! 2. **Self-open:** `open -a <bundle> 'kuiproof://open-self'`: the record
//!    holds `kuiproof://open-self`, then `kuiproof://self` exactly once
//!    (checks the open URL and the route together). LaunchServices picks
//!    the scheme's app for `kuiproof://self` itself: keep one url_echo
//!    bundle registered (`lsregister -u` any other copy).
//! 3. **At launch:** quit the app, then `open -a <bundle>
//!    'kuiproof://launch?n=2'`: the app starts and the record holds the URL
//!    exactly once. The gate is "exactly once"; its place against the
//!    first frame (`frames` on its line, after `setup`) is recorded, not
//!    gated: the OS does not promise when it sends the event.
//! 4. **A file at launch:** quit the app, then `open -a <bundle>
//!    sample.csv`: the record holds one `files=1` line with that path.
//! 5. **Control:** a build with the route's direct install removed
//!    (kui-host `app_events.rs`, `register_get_url` in `Installed::new`)
//!    run as check 3 loses the launch URL, which shows the check can fail.
//! 6. **Control:** a build whose launch observer does not set the
//!    open-documents handler again (kui-host `app_events.rs`, the block in
//!    `observe_launch` emptied) run as check 4 drops the file with no
//!    error: AppKit's own handler, set as it finishes launching, takes the
//!    event. The re-set is needed on a real launch.
//! 7. **Two links back to back:** with the app running,
//!    `open -a <bundle> 'kuiproof://a?n=1'; open -a <bundle>
//!    'kuiproof://b?n=2'`: the record holds `a`, then `b`, once each (also
//!    run with the two sent at the same moment: each arrives once).
//! 8. **A file and a link at launch:** quit the app, then
//!    `open -a <bundle> file.csv; open -a <bundle> 'kuiproof://c'`: the
//!    record holds one `files=1` line and one `url=` line, nothing lost or
//!    doubled.
//!
//! Checks 3 and 4 run again once the controls' builds are undone.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use kui_app::{AppEvent, WindowCounts, WindowOptions, run};
use kui_core::cells::Local;
use kui_core::phase::{Body, PaintCx, Rd, StateId, lane};
use kui_records::Paint;
use kui_types::files::FileRef;
use kui_types::host::OpenUrl;
use kui_types::{Color, Size};

/// The link that makes the app open [`SELF_URL`].
const OPEN_SELF: &str = "kuiproof://open-self";
/// The link the app opens for check 2.
const SELF_URL: &str = "kuiproof://self";

/// When the process started.
static STARTED: OnceLock<Instant> = OnceLock::new();

/// The record file.
fn record_path() -> PathBuf {
    if let Some(path) = std::env::var_os("KUI_URL_ECHO_RECORD") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let bundle = exe
        .ancestors()
        .nth(3)
        .filter(|app| app.extension().is_some_and(|e| e == "app"));
    bundle
        .map_or_else(|| exe.parent(), std::path::Path::parent)
        .unwrap_or_else(|| std::path::Path::new("."))
        .join("url_echo.record.txt")
}

/// Append one line to the record (and stderr): the times, the frame count
/// and `what`.
fn record(frames: u64, what: &str) {
    let t_ms = STARTED.get().map_or(0, |at| at.elapsed().as_millis());
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let line = format!("t_ms={t_ms} unix_ms={unix_ms} frames={frames} {what}");
    eprintln!("url_echo: {line}");
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(record_path())
    {
        let _ = writeln!(file, "{line}");
    }
}

/// What an event's record line says.
fn described(event: &AppEvent) -> String {
    match event {
        AppEvent::OpenUrl(url) => format!("url={url}"),
        AppEvent::OpenFiles(opened) => {
            let mut text = format!("files={} refused={}", opened.files.len(), opened.refused);
            for path in opened.files.iter().filter_map(FileRef::path) {
                text.push(' ');
                text.push_str(&path.to_string_lossy());
            }
            text
        }
        _ => "other".to_owned(),
    }
}

kui_core::state! {
    /// The events the window has handled.
    struct Echo {
        seen: Local<u32>,
    }
}

/// A bar per event handled (up to 24), so each one shows.
struct Bars {
    echo: StateId<Echo>,
}

impl Body for Bars {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let seen = *rd.local(&rd.state(self.echo).seen);
        for n in 0..seen.min(24) {
            let left = 20.0 + 18.0 * n as f32;
            cx.fill_rect(
                [left, 20.0, left + 12.0, 120.0],
                Paint::Literal(Color::rgb(90, 200, 120)),
            );
        }
    }
}

fn frames(counts: &Arc<WindowCounts>) -> u64 {
    counts.frames()
}

fn main() -> ExitCode {
    let _ = STARTED.set(Instant::now());
    record(0, &format!("start pid={}", std::process::id()));
    let options = WindowOptions {
        title: "kui: url echo".to_owned(),
        size: Size::new(480.0, 160.0),
        background: Color::rgb(24, 24, 28),
        ..WindowOptions::default()
    };
    let ran = run(options, |cx| {
        let echo = cx.insert_state(|cx| Echo { seen: cx.local(0) });
        let counts = cx.counts();
        let on_event = Arc::clone(&counts);
        cx.on_app_event(move |cx, event| {
            record(frames(&on_event), &described(event));
            cx.update(echo, |s, marks| s.seen.edit(marks, |n| *n += 1));
            if *event == AppEvent::OpenUrl(OPEN_SELF.to_owned()) {
                cx.host_send(OpenUrl::any(SELF_URL));
            }
        });
        let on_close = Arc::clone(&counts);
        cx.on_close(move |_| record(frames(&on_close), "close"));
        record(frames(&counts), "setup");
        Bars { echo }
    });
    match ran {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            record(0, &format!("error {error}"));
            ExitCode::FAILURE
        }
    }
}
