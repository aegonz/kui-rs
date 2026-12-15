//! A window whose one store saves only when the app goes to the background.
//!
//! `cargo run -p kui-app --release --example background_save -- <folder>`
//! (examples build with the `session` feature, through kui-app's
//! dev-dependency on itself). The folder may come from `KUI_CHECK_DIR`
//! instead.
//!
//! It opens a blank window, opens a kui-persist store, `mark.json` in
//! `<folder>`, whose quiet period and ceiling are ten minutes, and sets it
//! once as the window opens. Nothing else saves it before the run ends:
//! the file appears when the app resigns active or hides (the run starts
//! every pending save then), when the window is covered, or at the exit
//! flush. Activate another app and the file is there at once.
//!
//! Each step it reaches (`main`, `root` as the window's root is built,
//! `store` once the store opened, `set`, `run returned`) is printed and
//! appended to `<folder>/log.txt`, so a check that sees no `set` can tell
//! how far the launch got. A watch of its own, made after the run's,
//! appends `observed Deactivated n=1` or `observed Hidden n=1` when the
//! app goes to the background: its observer runs after the run's, so the
//! line says the run's returned. `n` counts the calls; a line is written
//! for the first eight and then at each power of two, so a storm of posts
//! shows without filling the log. A thread of its own appends the wall
//! clock (Unix milliseconds) to `<folder>/beats.txt` every 250 ms, so a
//! check can tell when the process stopped running.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kui_app::{WindowOptions, run};
use kui_core::phase::Body;
use kui_persist::{Durability, Persisted, Store, StoreOptions};
use kui_types::{Color, Size};
use serde::{Deserialize, Serialize};

/// What the store holds: set once, as the window opens.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Mark {
    set: u32,
}

impl Persisted for Mark {
    const NAME: &'static str = "mark";
    const VERSION: u32 = 1;
}

/// The store, kept open for the run.
static STORE: OnceLock<Store<Mark>> = OnceLock::new();

/// When `main` started.
static START: OnceLock<Instant> = OnceLock::new();

/// The window's content: nothing but its background.
struct Blank;

impl Body for Blank {}

/// Prints `step` (flushed) and appends it to `<folder>/log.txt`, with the
/// milliseconds since `main` started.
fn note(folder: &Path, step: &str) {
    let ms = START.get().map_or(0, |start| start.elapsed().as_millis());
    let line = format!("{step} ms={ms}");
    println!("{line}");
    let _ = std::io::stdout().flush();
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("log.txt"));
    if let Ok(mut log) = log {
        let _ = writeln!(log, "{line}");
    }
}

/// Appends the wall clock to `file` every 250 ms, on a thread of its own,
/// for the process's life.
fn beat(file: PathBuf) {
    let spawned = std::thread::Builder::new()
        .name("check-beat".to_owned())
        .spawn(move || {
            loop {
                let ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_millis());
                let beats = OpenOptions::new().create(true).append(true).open(&file);
                if let Ok(mut beats) = beats {
                    let _ = writeln!(beats, "{ms}");
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
    if let Err(error) = spawned {
        eprintln!("no heartbeat thread: {error}");
    }
}

fn main() -> ExitCode {
    START.get_or_init(Instant::now);
    let folder = std::env::var_os("KUI_CHECK_DIR").or_else(|| std::env::args_os().nth(1));
    let Some(folder) = folder.map(PathBuf::from) else {
        eprintln!("usage: background_save <folder> (or KUI_CHECK_DIR)");
        return ExitCode::from(2);
    };
    note(
        &folder,
        &format!(
            "main pid={} args={:?}",
            std::process::id(),
            std::env::args_os().collect::<Vec<_>>()
        ),
    );
    beat(folder.join("beats.txt"));
    let options = WindowOptions {
        title: "kui: background save".to_owned(),
        size: Size::new(360.0, 240.0),
        background: Color::rgb(24, 24, 28),
        ..WindowOptions::default()
    };
    let at = folder.clone();
    let ran = run(options, move |_| {
        note(&at, "root");
        let waits = StoreOptions {
            quiet: Duration::from_mins(10),
            ceiling: Duration::from_mins(10),
            durability: Durability::Full,
            pretty: false,
        };
        match Store::<Mark>::open(&at, waits) {
            Ok((store, _)) => {
                note(&at, "store");
                store.set(Mark { set: 1 });
                let _ = STORE.set(store);
                note(&at, "set");
                let seen = at.clone();
                let watch =
                    kui_host::app::background::BackgroundWatch::install(move |background| {
                        static CALLS: AtomicU64 = AtomicU64::new(0);
                        let n = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
                        if n <= 8 || n.is_power_of_two() {
                            note(&seen, &format!("observed {background:?} n={n}"));
                        }
                    });
                // Kept for the process's life.
                std::mem::forget(watch);
            }
            Err(error) => {
                note(&at, &format!("store-error {error:?}"));
                std::process::exit(1);
            }
        }
        Blank
    });
    note(&folder, &format!("run returned {ran:?}"));
    if ran.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
