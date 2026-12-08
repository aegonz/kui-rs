//! `SIGINT` and `SIGTERM` reach the app's callback on the main thread, and
//! a second one ends the process (host-seam note §3.3, decision 14).
//!
//! A signal acts on a whole process, so each case runs in a child process
//! of this test's own binary (`harness = false`: `main` is the process's
//! main thread, whose run loop drains the main queue). The parent reads
//! how the child ended:
//! - the first `SIGINT` calls back once and the process lives; a second
//!   ends it with `SIGINT`;
//! - a `SIGTERM` calls back the same way; a `SIGINT` after it ends the
//!   process;
//! - two signals that arrive before the first is handled end the process,
//!   with no call back;
//! - dropping the watch puts the default action back: a `SIGINT` then ends
//!   the process at once;
//! - the control: with no watch, `SIGINT` ends the process before the
//!   child prints anything after it.

#[cfg(target_os = "macos")]
fn main() {
    mac::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("test result: ok. 0 passed; 0 failed; 0 ignored (macOS only)");
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_int;
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use kui_host::app::signals::SignalQuit;
    use objc2_core_foundation_03::{CFRunLoop, kCFRunLoopDefaultMode};

    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    /// The environment variable that makes the binary a child running one
    /// case.
    const CASE: &str = "KUI_SIGNALS_CASE";

    // SAFETY: the C library's `kill`, which every process links.
    unsafe extern "C" {
        fn kill(pid: c_int, sig: c_int) -> c_int;
    }

    /// Send `signal_number` to this process, as Ctrl-C and `kill` do. (A
    /// signal sent to one thread, `raise`'s, never reaches a dispatch
    /// signal source on macOS.)
    fn send(signal_number: c_int) {
        let pid = c_int::try_from(std::process::id()).expect("a pid");
        // SAFETY: `kill` with this process's id and a valid signal number.
        let sent = unsafe { kill(pid, signal_number) };
        assert_eq!(sent, 0, "kill({signal_number})");
    }

    /// Turn the main run loop until `done` holds or two seconds pass.
    fn turn_until(done: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(2);
        while !done() && Instant::now() < until {
            // SAFETY: the default mode is a static CFString.
            CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.05, true);
        }
    }

    /// Print `line` and flush it, so the parent reads it even if the next
    /// signal ends the process.
    fn say(line: &str) {
        let mut out = std::io::stdout().lock();
        writeln!(out, "{line}").expect("stdout");
        out.flush().expect("stdout");
    }

    /// A watch counting its calls.
    fn watch() -> (SignalQuit, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let quit = SignalQuit::install(move || {
            counted.fetch_add(1, Ordering::Relaxed);
            say("called back");
        })
        .expect("installed");
        (quit, calls)
    }

    /// One case, in the child.
    fn child(case: &str) {
        match case {
            "second-ends" | "term-then-int" => {
                let (_quit, calls) = watch();
                let first = if case == "second-ends" {
                    SIGINT
                } else {
                    SIGTERM
                };
                send(first);
                turn_until(|| calls.load(Ordering::Relaxed) == 1);
                assert_eq!(calls.load(Ordering::Relaxed), 1, "the first called back");
                turn_until(|| false);
                assert_eq!(calls.load(Ordering::Relaxed), 1, "once");
                say("alive after the first");
                send(SIGINT);
                turn_until(|| false);
                say("survived the second");
            }
            "coalesced" => {
                let (_quit, _calls) = watch();
                send(SIGINT);
                send(SIGINT);
                turn_until(|| false);
                say("survived two");
            }
            "dropped" => {
                let (quit, _calls) = watch();
                drop(quit);
                say("dropped");
                send(SIGINT);
                say("survived after the drop");
            }
            "control" => {
                say("unwatched");
                send(SIGINT);
                say("survived unwatched");
            }
            other => panic!("no case {other}"),
        }
    }

    /// Run `case` in a child; its stdout and the signal that ended it.
    fn run_case(case: &str) -> (String, Option<i32>) {
        let out = Command::new(std::env::current_exe().expect("this binary"))
            .env(CASE, case)
            .output()
            .expect("the child ran");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("panicked"),
            "{case}: the child panicked: {stderr}"
        );
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            out.status.signal(),
        )
    }

    pub(super) fn run() {
        if let Ok(case) = std::env::var(CASE) {
            child(&case);
            return;
        }
        let (out, signal) = run_case("second-ends");
        assert_eq!(
            out, "called back\nalive after the first\n",
            "the first SIGINT called back once and the process lived"
        );
        assert_eq!(signal, Some(SIGINT), "the second SIGINT ended it");
        println!("test signals::a_second_sigint_ends_the_process ... ok");

        let (out, signal) = run_case("term-then-int");
        assert_eq!(out, "called back\nalive after the first\n");
        assert_eq!(signal, Some(SIGINT), "a SIGINT after a SIGTERM ended it");
        println!("test signals::sigterm_calls_back_too ... ok");

        let (out, signal) = run_case("coalesced");
        assert_eq!(out, "", "two before the first was handled: no call back");
        assert_eq!(signal, Some(SIGINT));
        println!("test signals::two_coalesced_signals_end_the_process ... ok");

        let (out, signal) = run_case("dropped");
        assert_eq!(out, "dropped\n", "the default action was back");
        assert_eq!(signal, Some(SIGINT));
        println!("test signals::the_drop_restores_the_default_action ... ok");

        let (out, signal) = run_case("control");
        assert_eq!(out, "unwatched\n", "an unwatched SIGINT ends the process");
        assert_eq!(signal, Some(SIGINT));
        println!("test signals::control_an_unwatched_sigint_ends_the_process ... ok");
        println!("test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
    }
}
