//! `SIGINT` and `SIGTERM` reach the app's callback, and a second one ends
//! the process (host-seam note §3.3, decision 14).
//!
//! A signal acts on a whole process, so each case runs in a child process
//! of this test's own binary (`harness = false`), which first puts both
//! signals at their default action. The parent reads how the child ended:
//! - the first `SIGINT` calls back once and the process lives; a second
//!   ends it with `SIGINT`;
//! - a `SIGTERM` calls back the same way; a `SIGINT` after it ends the
//!   process;
//! - two signals that arrive before the first is handled end the process
//!   (with no call back, or one when the first is handled before the
//!   second comes, as under load);
//! - a second signal ends the process while its main thread is blocked
//!   (an exit hook that hangs);
//! - once armed (the exit under way), the first `SIGINT` ends it, with no
//!   call back; a first `SIGTERM` is absorbed, with no call back, and a
//!   second ends it;
//! - a signal the app takes back during the watch (its own handler, or
//!   `SIG_IGN`) is not counted: the process lives through two of each;
//! - a process the app starts gets the default action back: `SIGINT` ends
//!   it;
//! - a signal the process already handles is not watched, and a handler
//!   installed after the watch stays at its drop;
//! - dropping the watch puts the default action back: a `SIGINT` then ends
//!   the process at once;
//! - the control: with no watch, `SIGINT` ends the process before the
//!   child prints anything after it.
//!
//! A child's waits count its own running, not the wall clock ([`Running`]):
//! the train's timing check and window runs stop lane test runs (SIGSTOP)
//! for minutes, child and parent together, and a wall-clock wait would run
//! out in the stop. So a child waits up to a minute of its running for what
//! must come (a call back, the signal that ends it), which a healthy case
//! gets in milliseconds, and lets two seconds of its running pass where it
//! checks that nothing more comes.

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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use kui_host::app::signals::SignalQuit;

    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    /// `SIG_DFL`, as `signal` takes it.
    const SIG_DFL: usize = 0;
    /// `SIG_IGN`, as `signal` takes it.
    const SIG_IGN: usize = 1;
    /// The environment variable that makes the binary a child running one
    /// case.
    const CASE: &str = "KUI_SIGNALS_CASE";

    // SAFETY: the C library's `kill` and `signal`, which every process
    // links; a handler is passed as a pointer-sized value.
    unsafe extern "C" {
        fn kill(pid: c_int, sig: c_int) -> c_int;
        fn signal(sig: c_int, handler: usize) -> usize;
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

    /// The most one poll of [`Running`] counts.
    const POLL_MOST: Duration = Duration::from_millis(100);

    /// How long a child waits for what must come: a call back, or the
    /// signal that ends it (milliseconds, when the case holds).
    const MUST_COME: Duration = Duration::from_mins(1);

    /// How long a child lets pass to see that nothing more comes.
    const NOTHING_MORE: Duration = Duration::from_secs(2);

    /// The time this process ran, read from its own polls: each adds the
    /// time since the last, but at most [`POLL_MOST`], so a stop (SIGSTOP
    /// and SIGCONT) counts as one poll.
    struct Running {
        last: Instant,
        ran: Duration,
    }

    impl Running {
        fn new() -> Self {
            Self::since(Instant::now())
        }

        fn since(start: Instant) -> Self {
            Self {
                last: start,
                ran: Duration::ZERO,
            }
        }

        /// The time run so far, this poll's share added.
        fn poll(&mut self) -> Duration {
            self.poll_at(Instant::now())
        }

        /// [`Running::poll`] at `now`.
        fn poll_at(&mut self, now: Instant) -> Duration {
            self.ran += now.saturating_duration_since(self.last).min(POLL_MOST);
            self.last = now;
            self.ran
        }
    }

    /// The children's clock, on instants the test moves: a gap of ten
    /// minutes (a stop) counts as [`POLL_MOST`], the gaps around it whole.
    fn a_stop_counts_as_one_poll() {
        let start = Instant::now();
        let mut running = Running::since(start);
        let ms = Duration::from_millis;
        assert_eq!(running.poll_at(start + ms(5)), ms(5));
        let resumed = start + ms(5) + Duration::from_mins(10);
        assert_eq!(running.poll_at(resumed), ms(5) + POLL_MOST);
        assert_eq!(running.poll_at(resumed + ms(5)), ms(10) + POLL_MOST);
        println!("test signals::a_stop_counts_as_one_poll ... ok");
    }

    /// Wait until `done` holds, or `within` of this process's running
    /// ([`Running`]) passes.
    fn wait_until_within(within: Duration, done: impl Fn() -> bool) {
        let mut running = Running::new();
        while !done() && running.poll() < within {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wait for what must come: until `done` holds, or [`MUST_COME`].
    fn wait_until(done: impl Fn() -> bool) {
        wait_until_within(MUST_COME, done);
    }

    /// Let [`NOTHING_MORE`] of this process's running pass.
    fn let_pass() {
        wait_until_within(NOTHING_MORE, || false);
    }

    /// Wait for the signal that ends this process; past [`MUST_COME`] it
    /// returns and the case prints that it survived.
    fn wait_to_be_ended() {
        wait_until_within(MUST_COME, || false);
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

    /// Set by [`custom`], a handler of the process's own.
    static CUSTOM: AtomicBool = AtomicBool::new(false);

    extern "C" fn custom(_signal: c_int) {
        CUSTOM.store(true, Ordering::Relaxed);
    }

    /// Handle `signal_number` with [`custom`].
    fn handle_custom(signal_number: c_int) {
        // SAFETY: `signal` with a valid signal number and a handler that
        // stores to an atomic.
        unsafe {
            signal(signal_number, custom as extern "C" fn(c_int) as usize);
        }
    }

    /// One case, in the child.
    fn child(case: &str) {
        for signal_number in [SIGINT, SIGTERM] {
            // SAFETY: `signal` with a valid signal number and `SIG_DFL`.
            unsafe {
                signal(signal_number, SIG_DFL);
            }
        }
        match case {
            "second-ends" | "term-then-int" => {
                let (_quit, calls) = watch();
                let first = if case == "second-ends" {
                    SIGINT
                } else {
                    SIGTERM
                };
                send(first);
                wait_until(|| calls.load(Ordering::Relaxed) == 1);
                assert_eq!(calls.load(Ordering::Relaxed), 1, "the first called back");
                let_pass();
                assert_eq!(calls.load(Ordering::Relaxed), 1, "once");
                say("alive after the first");
                send(SIGINT);
                wait_to_be_ended();
                say("survived the second");
            }
            "coalesced" => {
                let (_quit, _calls) = watch();
                send(SIGINT);
                send(SIGINT);
                wait_to_be_ended();
                say("survived two");
            }
            "blocked" => {
                let (_quit, calls) = watch();
                send(SIGINT);
                wait_until(|| calls.load(Ordering::Relaxed) == 1);
                say("blocking");
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(100));
                    send(SIGINT);
                });
                // The main thread is blocked, as by an exit hook that hangs.
                wait_to_be_ended();
                say("survived blocked");
            }
            "armed" => {
                let (quit, _calls) = watch();
                quit.arm();
                say("armed");
                send(SIGINT);
                wait_to_be_ended();
                say("survived armed");
            }
            "child-default" => {
                let (_quit, _calls) = watch();
                let status = Command::new("/bin/sh")
                    .args(["-c", "kill -INT $$; echo survived"])
                    .status()
                    .expect("sh ran");
                say(&format!("child {:?}", status.signal()));
            }
            "handled" => {
                handle_custom(SIGINT);
                let (quit, calls) = watch();
                send(SIGINT);
                wait_until(|| CUSTOM.load(Ordering::Relaxed));
                assert!(
                    CUSTOM.load(Ordering::Relaxed),
                    "the process's own handler ran"
                );
                assert_eq!(calls.load(Ordering::Relaxed), 0, "SIGINT is not watched");
                say("custom kept");
                send(SIGTERM);
                wait_until(|| calls.load(Ordering::Relaxed) == 1);
                say("term watched");
                drop(quit);
                CUSTOM.store(false, Ordering::Relaxed);
                send(SIGINT);
                wait_until(|| CUSTOM.load(Ordering::Relaxed));
                assert!(CUSTOM.load(Ordering::Relaxed), "still the process's own");
                say("custom after the drop");
            }
            "replaced" => {
                let (quit, _calls) = watch();
                handle_custom(SIGINT);
                drop(quit);
                send(SIGINT);
                wait_until(|| CUSTOM.load(Ordering::Relaxed));
                assert!(CUSTOM.load(Ordering::Relaxed), "the later handler stayed");
                say("later handler kept");
            }
            "dropped" => {
                let (quit, _calls) = watch();
                drop(quit);
                say("dropped");
                send(SIGINT);
                wait_to_be_ended();
                say("survived after the drop");
            }
            "control" => {
                say("unwatched");
                send(SIGINT);
                wait_to_be_ended();
                say("survived unwatched");
            }
            other => more(other),
        }
    }

    /// The cases past the armed `SIGINT` (an absorbed `SIGTERM`, a signal
    /// taken back), in the child.
    fn more(case: &str) {
        match case {
            "armed-term" => {
                let (quit, calls) = watch();
                quit.arm();
                say("armed");
                send(SIGTERM);
                let_pass();
                assert_eq!(calls.load(Ordering::Relaxed), 0, "absorbed, no call back");
                say("alive after a term");
                send(SIGTERM);
                wait_to_be_ended();
                say("survived two terms");
            }
            "taken-back" => {
                let (_quit, calls) = watch();
                handle_custom(SIGINT);
                // SAFETY: `signal` with a valid signal number and `SIG_IGN`.
                unsafe {
                    signal(SIGTERM, SIG_IGN);
                }
                for _ in 0..2 {
                    send(SIGINT);
                    send(SIGTERM);
                }
                let_pass();
                assert!(CUSTOM.load(Ordering::Relaxed), "the app's handler ran");
                assert_eq!(calls.load(Ordering::Relaxed), 0, "neither was counted");
                say("taken back");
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

    /// Run `case` and check its stdout and the signal that ended it.
    fn check(name: &str, case: &str, out: &str, ended_by: Option<i32>, why: &str) {
        check_any(name, case, &[out], ended_by, why);
    }

    /// [`check`], with any of `outs` as its stdout.
    fn check_any(name: &str, case: &str, outs: &[&str], ended_by: Option<i32>, why: &str) {
        let started = Instant::now();
        let (got, signal) = run_case(case);
        assert!(outs.contains(&got.as_str()), "{name}: {why}: {got:?}");
        assert_eq!(signal, ended_by, "{name}: {why}");
        println!("test signals::{name} ... ok ({:?})", started.elapsed());
    }

    pub(super) fn run() {
        if let Ok(case) = std::env::var(CASE) {
            child(&case);
            return;
        }
        a_stop_counts_as_one_poll();
        let once = "called back\nalive after the first\n";
        check(
            "a_second_sigint_ends_the_process",
            "second-ends",
            once,
            Some(SIGINT),
            "the first SIGINT called back once, the second ended it",
        );
        check(
            "sigterm_calls_back_too",
            "term-then-int",
            once,
            Some(SIGINT),
            "a SIGINT after a SIGTERM ended it",
        );
        // Two at once: usually coalesced into one event (no call back);
        // under load the first can be handled before the second comes
        // (one call back). Either way the second ends it.
        check_any(
            "two_coalesced_signals_end_the_process",
            "coalesced",
            &["", "called back\n"],
            Some(SIGINT),
            "two at once ended it",
        );
        check(
            "a_second_signal_ends_a_blocked_main_thread",
            "blocked",
            "called back\nblocking\n",
            Some(SIGINT),
            "the second ended it with the main thread blocked",
        );
        check(
            "an_armed_watch_ends_at_the_first_signal",
            "armed",
            "armed\n",
            Some(SIGINT),
            "armed, the first SIGINT ended it with no call back",
        );
        check(
            "an_armed_sigterm_is_absorbed_and_a_second_ends_it",
            "armed-term",
            "armed\nalive after a term\n",
            Some(SIGTERM),
            "armed, a first SIGTERM was absorbed and a second ended it",
        );
        check(
            "a_signal_the_app_takes_back_is_not_counted",
            "taken-back",
            "taken back\n",
            None,
            "two SIGINTs to the app's handler and two ignored SIGTERMs",
        );
        check(
            "a_started_process_gets_the_default_action",
            "child-default",
            "child Some(2)\n",
            None,
            "the started shell died of its own SIGINT",
        );
        check(
            "a_handled_signal_is_left_alone",
            "handled",
            "custom kept\ncalled back\nterm watched\ncustom after the drop\n",
            None,
            "SIGINT kept the process's handler before and after; SIGTERM was watched",
        );
        check(
            "a_later_handler_stays_at_the_drop",
            "replaced",
            "later handler kept\n",
            None,
            "the drop left a handler installed after the watch",
        );
        check(
            "the_drop_restores_the_default_action",
            "dropped",
            "dropped\n",
            Some(SIGINT),
            "the default action was back",
        );
        check(
            "control_an_unwatched_sigint_ends_the_process",
            "control",
            "unwatched\n",
            Some(SIGINT),
            "an unwatched SIGINT ends the process",
        );
        println!("test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
    }
}
