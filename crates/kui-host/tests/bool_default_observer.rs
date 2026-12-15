//! The track-click choice's observer (F-978) sees another process change a
//! default, through `ScrollTrackJumpsObserver`'s test hook on a key of the
//! test's own, so no test writes the user's real setting.
//!
//! Key-value observing calls back on the main thread, through its run loop,
//! for another process's change, so this test runs without the test harness
//! (`harness = false`): `main` is the process's main thread, makes and drops
//! the observer, and runs the run loop while a driving thread changes the
//! key with `defaults`, one child process each. It opens no window and
//! makes no app. It checks:
//! - a write of true, then of false, calls back with each, once;
//! - a write of true, then a delete, calls back with true, then false;
//! - a string written as `YES`, then `NO`, calls back with true, then false,
//!   as the defaults' boolean read takes them;
//! - after the observer drops, a write calls nothing.
//!
//! The key is `devKuiTestObserver<pid>` in the global domain, the real
//! setting's domain. It is deleted on every way out (a pass, a failure, a
//! panic, the watchdog), and a run first deletes the keys of runs whose
//! process is gone.

#[cfg(all(target_os = "macos", feature = "testing"))]
fn main() {
    mac::run();
}

#[cfg(not(all(target_os = "macos", feature = "testing")))]
fn main() {
    println!("test result: ok. 0 passed; 0 failed; 0 ignored (macOS only)");
}

#[cfg(all(target_os = "macos", feature = "testing"))]
mod mac {
    use std::process::Command;
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::time::Duration;

    use kui_host::window::ScrollTrackJumpsObserver;
    use objc2_foundation_03::{NSDate, NSRunLoop};

    const PREFIX: &str = "devKuiTestObserver";
    /// The longest a change may take to call back (the probe saw 7-12 ms
    /// on a loaded machine).
    const WAIT: Duration = Duration::from_secs(5);
    /// How long a step listens for a call that must not come.
    const QUIET: Duration = Duration::from_millis(500);
    /// The whole test's limit: the watchdog deletes the key and exits.
    const LIMIT: Duration = Duration::from_mins(1);
    /// The checks' names, as the harness would list them. They run in one
    /// sequence, on one key.
    const NAMES: [&str; 4] = [
        "a_write_calls_back_with_each_value_once",
        "a_delete_calls_back_with_false",
        "a_string_reads_as_the_boolean_read_does",
        "a_dropped_observer_calls_nothing",
    ];

    /// What the driving thread asks of the main thread.
    enum Ask {
        /// Drop the observer, then answer on the channel.
        Drop(Sender<()>),
        /// The steps ended: `Ok(passed)` or the failure.
        Done(Result<usize, String>),
    }

    pub fn run() {
        // As the harness would: `--list` lists, `--ignored` runs nothing
        // (none is ignored), and a filter that names none of the checks
        // runs nothing, so such a run writes no default.
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|arg| arg == "--list") {
            for name in NAMES {
                println!("{name}: test");
            }
            return;
        }
        let filters: Vec<&String> = args.iter().filter(|arg| !arg.starts_with('-')).collect();
        let wanted = filters.is_empty()
            || NAMES
                .iter()
                .any(|name| filters.iter().any(|filter| name.contains(filter.as_str())));
        if !wanted || args.iter().any(|arg| arg == "--ignored") {
            println!(
                "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; {} filtered out",
                NAMES.len()
            );
            return;
        }
        let key = format!("{PREFIX}{}", std::process::id());
        sweep_dead_runs();
        // A key of this pid can only be a dead run's (a kill, then the pid
        // reused): delete it.
        delete_if_present(&key);
        let watchdog_key = key.clone();
        std::thread::spawn(move || {
            std::thread::sleep(LIMIT);
            delete_if_present(&watchdog_key);
            eprintln!("bool_default_observer: over {LIMIT:?}; the key is deleted");
            std::process::exit(1);
        });

        let (calls, called) = mpsc::channel::<bool>();
        let observer = ScrollTrackJumpsObserver::for_key_testing(&key, move |value| {
            let _ = calls.send(value);
        });
        let Some(observer) = observer else {
            fail(&key, "no observer on the main thread");
        };
        let mut observer = Some(observer);

        let (ask, asked) = mpsc::channel::<Ask>();
        let driving_key = key.clone();
        std::thread::spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                steps(&driving_key, &called, &ask)
            }));
            let done = done.unwrap_or_else(|panic| {
                Err(panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_else(|| "a panic".to_owned()))
            });
            let _ = ask.send(Ask::Done(done));
        });

        // The main thread runs its run loop, where the calls come, and
        // drops the observer when asked.
        let done = loop {
            let until = NSDate::dateWithTimeIntervalSinceNow(0.02);
            NSRunLoop::currentRunLoop().runUntilDate(&until);
            match asked.try_recv() {
                Ok(Ask::Drop(dropped)) => {
                    drop(observer.take());
                    let _ = dropped.send(());
                }
                Ok(Ask::Done(done)) => break done,
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    break Err("the driving thread ended without an answer".to_owned());
                }
            }
        };
        drop(observer);
        delete_if_present(&key);
        match done {
            Ok(passed) => {
                println!("test result: ok. {passed} passed; 0 failed; 0 ignored");
            }
            Err(why) => fail(&key, &why),
        }
    }

    /// The checks, on the driving thread; how many passed.
    fn steps(key: &str, called: &Receiver<bool>, ask: &Sender<Ask>) -> Result<usize, String> {
        let mut passed = 0;

        defaults(&["write", "-g", key, "-bool", "true"]);
        expect(called, true, "a write of true")?;
        defaults(&["write", "-g", key, "-bool", "false"]);
        expect(called, false, "a write of false")?;
        quiet(called, "after the writes")?;
        println!("test a_write_calls_back_with_each_value_once ... ok");
        passed += 1;

        defaults(&["write", "-g", key, "-bool", "true"]);
        expect(called, true, "a write of true before the delete")?;
        defaults(&["delete", "-g", key]);
        expect(called, false, "the delete (unset reads as false)")?;
        quiet(called, "after the delete")?;
        println!("test a_delete_calls_back_with_false ... ok");
        passed += 1;

        defaults(&["write", "-g", key, "-string", "YES"]);
        expect(called, true, "a string YES")?;
        defaults(&["write", "-g", key, "-string", "NO"]);
        expect(called, false, "a string NO")?;
        quiet(called, "after the strings")?;
        println!("test a_string_reads_as_the_boolean_read_does ... ok");
        passed += 1;

        let (dropped, was_dropped) = mpsc::channel();
        ask.send(Ask::Drop(dropped))
            .map_err(|_| "the main thread is gone".to_owned())?;
        was_dropped
            .recv_timeout(WAIT)
            .map_err(|_| "the main thread did not drop the observer".to_owned())?;
        defaults(&["write", "-g", key, "-bool", "true"]);
        quiet(called, "after the observer dropped")?;
        println!("test a_dropped_observer_calls_nothing ... ok");
        passed += 1;
        Ok(passed)
    }

    /// The next call is `want`, within [`WAIT`].
    fn expect(called: &Receiver<bool>, want: bool, what: &str) -> Result<(), String> {
        match called.recv_timeout(WAIT) {
            Ok(got) if got == want => Ok(()),
            Ok(got) => Err(format!("{what}: called back with {got}, not {want}")),
            Err(RecvTimeoutError::Timeout) => Err(format!("{what}: no call in {WAIT:?}")),
            Err(RecvTimeoutError::Disconnected) => Err(format!("{what}: the observer is gone")),
        }
    }

    /// No call comes within [`QUIET`].
    fn quiet(called: &Receiver<bool>, what: &str) -> Result<(), String> {
        match called.recv_timeout(QUIET) {
            Ok(got) => Err(format!("{what}: an extra call with {got}")),
            Err(_) => Ok(()),
        }
    }

    /// Run `defaults` with `args`; a failure panics (the driving thread
    /// catches it, and the key is deleted).
    fn defaults(args: &[&str]) {
        let status = Command::new("/usr/bin/defaults")
            .args(args)
            .status()
            .expect("defaults runs");
        assert!(status.success(), "defaults {args:?} failed: {status}");
    }

    fn exists(key: &str) -> bool {
        Command::new("/usr/bin/defaults")
            .args(["read", "-g", key])
            .output()
            .is_ok_and(|out| out.status.success())
    }

    fn delete_if_present(key: &str) {
        if exists(key) {
            let _ = Command::new("/usr/bin/defaults")
                .args(["delete", "-g", key])
                .status();
        }
    }

    /// Delete the keys of earlier runs whose process is gone (a kill
    /// that left one behind).
    fn sweep_dead_runs() {
        let Ok(out) = Command::new("/usr/bin/defaults")
            .args(["read", "-g"])
            .output()
        else {
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let Some(rest) = line.trim().strip_prefix(PREFIX) else {
                continue;
            };
            let pid: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if pid.is_empty() {
                continue;
            }
            let alive = Command::new("/bin/kill")
                .args(["-0", &pid])
                .output()
                .is_ok_and(|out| out.status.success());
            if !alive {
                delete_if_present(&format!("{PREFIX}{pid}"));
            }
        }
    }

    fn fail(key: &str, why: &str) -> ! {
        delete_if_present(key);
        eprintln!("bool_default_observer failed: {why}");
        println!("test result: FAILED. 0 passed; 1 failed; 0 ignored");
        std::process::exit(1);
    }
}
