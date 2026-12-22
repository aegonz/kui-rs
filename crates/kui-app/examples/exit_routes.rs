//! A window proof for the run's exit routes (F-745): the exit hook writes
//! why the run ended.
//!
//! `cargo run -p kui-app --example exit_routes` (add `-- --hook-sleep` for
//! a hook that sleeps 2 s before it writes, to send a signal during it).
//!
//! It opens an empty window and prints its pid and its log's path
//! (`exit_routes.log` in the temporary directory). Each run appends its
//! lines there and on stdout, each with the milliseconds since start:
//! - `start pid N`;
//! - `on_close ran` (the window's close handler, on its UI thread);
//! - `hook sleeping` (with `--hook-sleep`);
//! - `hook reason R closed_cleanly B`;
//! - `hook wait A`: one bounded wait in the hook (`ExitCx::wait`) on a
//!   main-thread request, which answers `Some(Err(Closed))` at once (no
//!   worker service exists yet to wait on);
//! - `run_scoped returned Ok(())`: never after AppKit's `terminate:` (the
//!   process ends as the hook returns) or a signal that ended the process.
//!
//! The Debug menu's Terminate (Cmd-T) calls AppKit's `terminate:` on the
//! main thread, as code outside KUI (an updater, a plug-in) would.
//!
//! | Route | Hook reason |
//! |---|---|
//! | the close button | `WindowClosed` |
//! | Cmd-Q, the Dock's Quit, a quit Apple event | `Quit` |
//! | a logout, a restart, a shutdown | `System` |
//! | `kill -INT <pid>`, `kill -TERM <pid>` | `Signal` |
//! | `kill -INT <pid>; kill -INT <pid>` (back to back) | the process dies of `SIGINT`, no hook line |
//! | `--hook-sleep`, Cmd-Q, then `kill -INT` during the sleep | dies of `SIGINT` after `hook sleeping` |
//! | `--hook-sleep`, Cmd-Q, then `kill -TERM` during the sleep | absorbed: the hook's lines follow; a second `kill -TERM` ends it |
//! | Debug > Terminate | `Terminated` (no `run_scoped returned`) |

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_app::{ExitCx, LaunchCx, SetupCx, WindowOptions, run_scoped};
use kui_core::input::{Command, Event, Handled};
use kui_core::node::NodeFlags;
use kui_core::phase::{Body, Config, EventCx, Lease};
use kui_types::host::Activate;
use kui_types::{CheckedBar, Color, CommandId, Item, Menu, Size, assert_bar, plain};

/// The Debug menu's Terminate.
const TERMINATE: CommandId = CommandId(1);

/// The app menu (its Quit is Cmd-Q), Debug and Window.
const BAR: CheckedBar = assert_bar(&[
    Menu::app(&[]),
    Menu::new(
        plain("Debug"),
        &[Item::new(plain("Terminate (AppKit)"), TERMINATE)
            .key('t', kui_types::Modifiers::PRIMARY)],
    ),
    Menu::Window,
]);

/// The run's log: a file the lines are appended to, and stdout.
struct Log {
    path: PathBuf,
    start: Instant,
}

impl Log {
    /// Append `line` to the file and print it, with the milliseconds
    /// since start.
    fn line(&self, line: &str) {
        let ms = self.start.elapsed().as_millis();
        let text = format!("+{ms}ms {line}");
        println!("{text}");
        match OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(mut file) => {
                let _ = writeln!(file, "{text}");
            }
            Err(error) => eprintln!("exit_routes: {}: {error}", self.path.display()),
        }
    }
}

/// The app's scope: the log.
struct Scope {
    log: Log,
}

/// The window's root: it takes the menu's commands.
struct Root;

impl Root {
    fn new(lease: &mut Lease<'_>) -> Self {
        let root = lease.root();
        lease
            .set_flags(root, NodeFlags::KEYS | NodeFlags::FOCUSABLE)
            .expect("the root's flags");
        lease.focus(Some(root));
        Self
    }
}

impl Body for Root {
    fn event(&mut self, _: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match *event {
            Event::Command {
                command: Command::App(TERMINATE),
                ..
            } => {
                terminate();
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

/// Call AppKit's `terminate:` on the main thread, soon.
#[cfg(target_os = "macos")]
fn terminate() {
    use block2_06::RcBlock;
    use objc2_06::MainThreadMarker;
    use objc2_app_kit_03::NSApplication;
    use objc2_foundation_03::NSOperationQueue;

    let block = RcBlock::new(|| {
        if let Some(mtm) = MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).terminate(None);
        }
    });
    // SAFETY: the block captures nothing.
    unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&block) };
}

/// Off macOS there is no `terminate:`.
#[cfg(not(target_os = "macos"))]
fn terminate() {
    eprintln!("exit_routes: terminate: is AppKit's");
}

fn main() -> ExitCode {
    let hook_sleep = std::env::args().any(|arg| arg == "--hook-sleep");
    let start = Instant::now();
    let path = std::env::temp_dir().join("exit_routes.log");
    let log = Log {
        path: path.clone(),
        start,
    };
    println!("exit_routes: log {}", log.path.display());
    log.line(&format!("start pid {}", std::process::id()));
    let options = WindowOptions {
        title: "kui: exit routes".to_owned(),
        size: Size::new(480.0, 240.0),
        background: Color::rgb(24, 24, 28),
        config: Config {
            menu_bar: &BAR,
            ..Config::default()
        },
        ..WindowOptions::default()
    };
    let result = run_scoped(
        options,
        move |_: &mut LaunchCx<'_>| Scope { log },
        |setup: &mut SetupCx<'_>, scope: &Arc<Scope>| {
            let closing = Arc::clone(scope);
            setup.on_close(move |_| closing.log.line("on_close ran"));
            Root::new(setup)
        },
        move |scope: Arc<Scope>, cx: &mut ExitCx<'_>| {
            if hook_sleep {
                scope.log.line("hook sleeping");
                std::thread::sleep(Duration::from_secs(2));
            }
            scope.log.line(&format!(
                "hook reason {:?} closed_cleanly {}",
                cx.reason(),
                cx.closed_cleanly()
            ));
            let request = cx.host().request(Activate);
            let answer = cx.wait(request, Duration::from_secs(1));
            scope.log.line(&format!("hook wait {answer:?}"));
        },
    );
    Log { path, start }.line(&format!("run_scoped returned {result:?}"));
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
