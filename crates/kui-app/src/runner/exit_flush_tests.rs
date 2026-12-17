//! The stores' exit flush (design 1.12 §3.6; tests 30, 31, 32, 65 and 66),
//! the early saves and the save thread's class.
//!
//! Each case runs in a child process of its own: this test binary run again
//! with the case named in [`CHILD`]. kui-persist's save thread and its list
//! of stores belong to the process, so a case's unsaved or stuck store would
//! hold up the other tests' exits (each exit's flush would wait for it, and
//! their worker drains would shift), and a stuck one would outlive its case.
//! A child that has not ended within [`WATCHDOG`] of the parent's running
//! time is killed, and its case fails (an exit that hangs); a child whose
//! parent is gone ends itself soon after.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use kui_persist::{Durability, Flushed, Persisted, Store, StoreOptions};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::tests::exit_executor;
use super::*;
use crate::persist::PERSIST_FLUSH_BOUND;
use crate::persist::tests::{flushes, last, last_wait};
use crate::test_time::{NO_HURRY, Running, counted, strict};

/// The child's environment variable: the case it runs.
const CHILD: &str = "KUI_APP_EXIT_FLUSH_CHILD";

/// The child's environment variable: its parent's process id.
const PARENT: &str = "KUI_APP_EXIT_FLUSH_PARENT";

/// How long a child may run before it is killed and its case fails, in
/// the parent's running time ([`Running`]: a stopped or loaded parent
/// counts little of a stop, while a child that hangs still fails after
/// about this).
const WATCHDOG: Duration = Duration::from_secs(30);

/// What a bounded exit may take past [`PERSIST_FLUSH_BOUND`] on the wall
/// clock, asserted only under [`strict`] (the timing check's quiet run;
/// elsewhere [`LOOSE`] holds, in counted time): the hook, the worker's stop
/// and the scheduler. The design's row `exit/flush_bound` gives 5 ms on a
/// quiet machine; each case prints the whole exit's time and the flush's
/// own wait.
const SLACK: Duration = Duration::from_millis(100);

/// A bound on an exit with a held store, in counted time ([`counted`]),
/// that a loaded machine's scheduler cannot reach and a flush that
/// overruns its bound on a held store does: four times
/// [`PERSIST_FLUSH_BOUND`].
const LOOSE: Duration = PERSIST_FLUSH_BOUND.saturating_mul(4);

/// The child: runs the case [`CHILD`] names, and says it passed. Does
/// nothing outside a case's own run.
#[test]
fn child() {
    let Ok(case) = std::env::var(CHILD) else {
        return;
    };
    // A child whose parent was killed inside the watchdog's window has no
    // one to kill it: it ends itself, failing, once it sees the parent gone
    // (an order, not a time, so a stopped or loaded machine cannot end a
    // healthy case). The parent names itself, so one gone before the child
    // first looks counts too. Off Unix, where no parent can be read, after
    // a wall-clock time, which a stopped machine can cut short (no KUI
    // target today).
    #[cfg(unix)]
    {
        let parent: u32 = std::env::var(PARENT)
            .ok()
            .and_then(|id| id.parse().ok())
            .expect("the parent named itself");
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(100));
                if std::os::unix::process::parent_id() != parent {
                    std::process::exit(3);
                }
            }
        });
    }
    #[cfg(not(unix))]
    thread::spawn(|| {
        thread::sleep(WATCHDOG + Duration::from_secs(5));
        std::process::exit(3);
    });
    match case.as_str() {
        "routes" => routes(),
        "bounded" => bounded(),
        "slow_close" => slow_close(),
        "hook_panic" => hook_panic(),
        "hung_update" => hung_update(),
        "soon" => soon(),
        "class" => class(true),
        "class_control" => class(false),
        #[cfg(target_os = "macos")]
        "session_marker" => session_marker(),
        other => panic!("no exit-flush case {other:?}"),
    }
    println!("exit-flush case {case} passed");
}

/// Kills the child if the parent's case ends without waiting for it.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Reads a child's pipe to its end on a thread of its own.
fn drain(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_string(&mut text);
        }
        text
    })
}

/// Runs `case` in a child process and fails unless it passed: it ended
/// within [`WATCHDOG`] of this process's running time (else it is killed),
/// with success, saying so.
fn in_child(case: &str) {
    let test = concat!(module_path!(), "::child");
    let test = test.split_once("::").map_or(test, |(_, path)| path);
    let mut child = Reaped(
        Command::new(std::env::current_exe().expect("the test binary"))
            .args([test, "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, case)
            .env(PARENT, std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the child"),
    );
    let out = drain(child.0.stdout.take());
    let err = drain(child.0.stderr.take());
    let mut running = Running::new();
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("the child's status") {
            break Some(status);
        }
        if running.poll() >= WATCHDOG {
            let _ = child.0.kill();
            let _ = child.0.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    let Some(status) = status else {
        panic!(
            "exit-flush case {case}: the child had not ended after {WATCHDOG:?} (an exit that \
             hangs), and was killed\n--- stdout\n{out}\n--- stderr\n{err}"
        );
    };
    assert!(
        status.success() && out.contains(&format!("exit-flush case {case} passed")),
        "exit-flush case {case} failed ({status})\n--- stdout\n{out}\n--- stderr\n{err}"
    );
    // The case's readings (its exit times), shown with `--nocapture`.
    print!("{out}");
}

/// A folder of its own for one store set, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(case: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("kui-app-exit-{case}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Options under which no store saves on its own during a case: only a
/// flush, or an early save, writes.
fn waiting() -> StoreOptions {
    StoreOptions {
        quiet: Duration::from_mins(10),
        ceiling: Duration::from_mins(10),
        durability: Durability::Barrier,
        pretty: false,
    }
}

fn open<T: Persisted>(dir: &TempDir) -> Store<T> {
    Store::<T>::open(&dir.0, waiting()).expect("open").0
}

/// The value `<NAME>.json` in `dir` holds, if there is one.
fn on_disk<T: Persisted>(dir: &Path) -> Option<T> {
    let bytes = std::fs::read(dir.join(format!("{}.json", T::NAME))).ok()?;
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).expect("an envelope");
    Some(serde_json::from_value(envelope["data"].clone()).expect("the value"))
}

/// What the close handler and the exit hook hand to one store.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    closed: u32,
    hooked: u32,
}

impl Persisted for Note {
    const NAME: &'static str = "note";
    const VERSION: u32 = 1;
}

/// A second store, which only the hook changes.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Other {
    n: u32,
}

impl Persisted for Other {
    const NAME: &'static str = "other";
    const VERSION: u32 = 1;
}

/// A window whose close handler runs `on_close` on its UI thread, closed
/// as the run's exit closes it: the UI thread ends (or is detached at the
/// exit bound) and `ending` records how.
fn close_with(ending: &mut Ending, on_close: impl FnOnce() + Send + 'static) -> UiThreadExit {
    let wake = WakeSlot::new();
    let mut core = CoreWindow::new(
        Viewport {
            width: 100,
            height: 100,
            scale: 1.0,
        },
        &wake,
        Config::default(),
        move |cx: &mut SetupCx<'_>| cx.on_close(move |_| on_close()),
        None,
    );
    let handle = UiThread {
        name: "kui-ui-exit-flush-test".to_owned(),
        on_exit: None,
        on_death: None,
    }
    .spawn_with(wake, move || {
        <CoreWindow as UiCore<()>>::finish(&mut core);
    })
    .expect("spawn");
    close_window(
        handle,
        Arc::new(()),
        UI_THREAD_EXIT_TIMEOUT,
        ending,
        |_: &()| {},
    )
}

/// Runs the run's last steps with `hook` and returns how long they took.
fn timed_end(hook: Option<ExitHook>, ending: Ending, terminating: bool) -> Duration {
    let executor = exit_executor();
    let start = Instant::now();
    end_run(&executor, hook, ending, Duration::ZERO, terminating);
    start.elapsed()
}

/// Test 30 (`exit_routes_flush`): for each way a run ends, the exit
/// flushes every open store once, after the window's close handler and the
/// exit hook: each store's file holds what both handed over, and only a
/// flush could have written it (the stores' quiet periods are ten
/// minutes).
#[test]
fn exit_routes_flush() {
    in_child("routes");
}

fn routes() {
    let reasons = [
        ExitReason::WindowClosed,
        ExitReason::Quit,
        ExitReason::System,
        ExitReason::Signal,
        ExitReason::Died,
        ExitReason::Terminated,
        ExitReason::NotOpened,
    ];
    for (n, reason) in (1..).zip(reasons) {
        let dir = TempDir::new("routes");
        let (note, other) = (open::<Note>(&dir), open::<Other>(&dir));
        let mut ending = Ending::default();
        ending.record(reason);
        let closing = note.clone();
        let exit = close_with(&mut ending, move || {
            closing.update(|note| note.closed = n);
        });
        assert_eq!(exit, UiThreadExit::Returned, "{reason:?}");
        let (hooked, hooked_other) = (note.clone(), other.clone());
        let hook: ExitHook = Box::new(move |_: &mut ExitCx<'_>| {
            hooked.update(|note| note.hooked = n);
            hooked_other.set(Other { n });
        });
        let before = flushes();
        timed_end(Some(hook), ending, reason == ExitReason::Terminated);
        assert_eq!(flushes(), before + 1, "{reason:?}: one exit flush");
        assert_eq!(last(), Some(Flushed::Saved), "{reason:?}");
        assert_eq!(
            on_disk::<Note>(&dir.0),
            Some(Note {
                closed: n,
                hooked: n
            }),
            "{reason:?}: the close handler's and the hook's changes"
        );
        assert_eq!(on_disk::<Other>(&dir.0), Some(Other { n }), "{reason:?}");
    }
}

/// Set once [`Stuck`]'s good save is in its file: its every later save
/// never finishes.
static NEVER: AtomicBool = AtomicBool::new(false);

/// A store whose saves never finish once [`NEVER`] is set: its value's
/// serialization parks the save thread for good.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Stuck(u32);

#[derive(Serialize, Deserialize)]
struct StuckData {
    n: u32,
}

impl Serialize for Stuck {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        while NEVER.load(Ordering::SeqCst) {
            thread::park();
        }
        StuckData { n: self.0 }.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Stuck {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        StuckData::deserialize(deserializer).map(|data| Self(data.n))
    }
}

impl Persisted for Stuck {
    const NAME: &'static str = "stuck";
    const VERSION: u32 = 1;
}

/// The value read back from a file of [`Stuck`]'s, without serializing.
fn stuck_on_disk(dir: &Path) -> Option<u32> {
    let bytes = std::fs::read(dir.join("stuck.json")).ok()?;
    let envelope: serde_json::Value = serde_json::from_slice(&bytes).expect("an envelope");
    envelope["data"]["n"].as_u64().map(|n| n as u32)
}

/// A store whose last good save is `first`, then changed to `then`.
fn saved_then_changed<T: Persisted>(dir: &TempDir, first: T, then: T) -> Store<T> {
    let store = open::<T>(dir);
    store.set(first);
    assert_eq!(store.flush(Duration::from_mins(1)), Flushed::Saved);
    store.set(then);
    store
}

/// Test 31 (`flush_bounded`): a store whose save never finishes does not
/// hold the exit past [`PERSIST_FLUSH_BOUND`] (plus [`SLACK`] on a quiet
/// machine, under [`strict`]; [`LOOSE`] in counted time on any); the exit
/// did wait for it, the flush says it timed out, and the file is the last
/// good save. On the timing check's strict list.
#[test]
fn flush_bounded() {
    in_child("bounded");
}

fn bounded() {
    let dir = TempDir::new("bounded");
    let store = saved_then_changed(&dir, Stuck(1), Stuck(1));
    NEVER.store(true, Ordering::SeqCst);
    store.set(Stuck(2));
    let (took, counted_took) = counted(|| timed_end(None, Ending::default(), false));
    println!(
        "bounded: the exit took {took:?} ({counted_took:?} counted), the flush {:?} (bound {PERSIST_FLUSH_BOUND:?})",
        last_wait()
    );
    assert_eq!(last(), Some(Flushed::TimedOut));
    assert!(
        took >= PERSIST_FLUSH_BOUND,
        "it waited for the store: {took:?}"
    );
    assert!(counted_took < LOOSE, "bounded: {counted_took:?} counted");
    if strict() {
        assert!(took <= PERSIST_FLUSH_BOUND + SLACK, "bounded: {took:?}");
    }
    assert_eq!(stuck_on_disk(&dir.0), Some(1), "the last good save");
    // The save thread stays parked in the value's serialization until the
    // child ends.
    std::mem::forget(store);
}

/// Test 32 (`slow_on_close_last_complete`): a close handler past the exit
/// bound, detached while it still runs: it handed one store its whole
/// value, then stuck inside a second store's `update`, half done. The hook
/// reads an unclean close; the exit still flushes, and is bounded: the
/// first store's file holds the last complete hand-over, the second's its
/// last good save, never the half-written value.
///
/// The bound is an order first: the exit returns while the handler is
/// still stuck, for good, and the flush says it timed out on the store the
/// handler holds. The exit is then held to a loose bound in counted time
/// ([`LOOSE`]); test 31 times the bound closely. The first store's file is
/// read once it lands: only the exit flush can write it (the quiet periods
/// are ten minutes), and on a loaded disk it may land after the flush has
/// timed out on the other.
#[test]
fn slow_on_close_last_complete() {
    in_child("slow_close");
}

fn slow_close() {
    let dir = TempDir::new("slow_close");
    let note = open::<Note>(&dir);
    let other = saved_then_changed(&dir, Other { n: 1 }, Other { n: 1 });
    let (entered_tx, entered) = mpsc::channel();
    let (handed, half) = (note.clone(), other.clone());
    let mut ending = Ending::default();
    ending.record(ExitReason::Quit);
    let exit = close_with(&mut ending, move || {
        handed.set(Note {
            closed: 7,
            hooked: 0,
        });
        half.update(|other| {
            other.n = 99;
            let _ = entered_tx.send(());
            loop {
                thread::park();
            }
        });
    });
    // The handler says so before it sticks; one that ended first dropped
    // its sender: the error.
    entered
        .recv()
        .expect("the handler reached the second store");
    assert_eq!(exit, UiThreadExit::Detached);
    let clean = Arc::new(AtomicBool::new(true));
    let read = Arc::clone(&clean);
    let hook: ExitHook = Box::new(move |cx: &mut ExitCx<'_>| {
        read.store(cx.closed_cleanly(), Ordering::SeqCst);
    });
    let before = flushes();
    let (took, counted_took) = counted(|| timed_end(Some(hook), ending, false));
    println!(
        "slow_close: the exit took {took:?} ({counted_took:?} counted), the flush {:?}",
        last_wait()
    );
    assert_eq!(
        flushes(),
        before + 1,
        "the exit flushed though the close was not clean"
    );
    assert_eq!(
        last(),
        Some(Flushed::TimedOut),
        "the second store stays held"
    );
    assert!(
        !clean.load(Ordering::SeqCst),
        "the hook read an unclean close"
    );
    assert!(
        counted_took < LOOSE,
        "the exit overran the flush's bound: {counted_took:?} counted"
    );
    let handed = Note {
        closed: 7,
        hooked: 0,
    };
    let mut running = Running::new();
    while on_disk::<Note>(&dir.0).as_ref() != Some(&handed) {
        assert!(
            running.poll() < WATCHDOG / 2,
            "the last complete hand-over: {:?}",
            on_disk::<Note>(&dir.0)
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        on_disk::<Other>(&dir.0),
        Some(Other { n: 1 }),
        "the last good save, not the half-written value"
    );
    std::mem::forget(other);
}

/// Test 65 (`flush_on_hook_panic`): an exit hook that panics: every store
/// is flushed first, then the unwind goes on; inside AppKit's
/// `terminate:` the panic is logged instead, and the stores are flushed
/// the same.
#[test]
fn flush_on_hook_panic() {
    in_child("hook_panic");
}

fn hook_panic() {
    for terminating in [false, true] {
        let dir = TempDir::new("hook_panic");
        let (note, other) = (open::<Note>(&dir), open::<Other>(&dir));
        other.set(Other { n: 5 });
        let hooked = note.clone();
        let hook: ExitHook = Box::new(move |_: &mut ExitCx<'_>| {
            hooked.update(|note| note.hooked = 3);
            panic!("a planted hook panic");
        });
        let before = flushes();
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            timed_end(Some(hook), Ending::default(), terminating);
        }));
        assert_eq!(
            ran.is_err(),
            !terminating,
            "the unwind went on, but not in terminate:"
        );
        assert_eq!(flushes(), before + 1, "one exit flush");
        assert_eq!(
            on_disk::<Note>(&dir.0),
            Some(Note {
                closed: 0,
                hooked: 3
            }),
            "terminating: {terminating}"
        );
        assert_eq!(on_disk::<Other>(&dir.0), Some(Other { n: 5 }));
    }
}

/// The runner's last step: a launch marker a pull put back after
/// `at_exit` read the slot, which the exit's flush cannot reach (the next
/// pull is held at its start, so the flush times out), is gone once the
/// run's last steps return: the session's look after the flush removes it.
#[cfg(target_os = "macos")]
#[test]
fn exit_removes_a_marker_the_flush_missed() {
    in_child("session_marker");
}

#[cfg(target_os = "macos")]
fn session_marker() {
    let dir = TempDir::new("session_marker");
    let (run, marker, let_go) =
        crate::session::tests::a_run_whose_flush_misses_a_put_back(&dir.0, "main");
    let session = RunSession::from_run(run);
    let executor = exit_executor();
    end_run_with_session(
        Some(&session),
        &executor,
        None,
        Ending::default(),
        Duration::ZERO,
        false,
    );
    let stayed = marker.exists();
    drop(let_go);
    assert!(
        !stayed,
        "the exit left a marker a pull put back after at_exit"
    );
}

/// Test 66 (`hung_update_does_not_hold_exit`): a thread parked for good
/// inside a store's `update`, holding its value's lock: the exit returns
/// within the bound (as test 31 reads it), and the file is the last good
/// save. On the timing check's strict list.
#[test]
fn hung_update_does_not_hold_exit() {
    in_child("hung_update");
}

fn hung_update() {
    let dir = TempDir::new("hung_update");
    let store = saved_then_changed(&dir, Other { n: 1 }, Other { n: 2 });
    let (entered_tx, entered) = mpsc::channel();
    let held = store.clone();
    thread::spawn(move || {
        held.update(|other| {
            other.n = 3;
            let _ = entered_tx.send(());
            loop {
                thread::park();
            }
        });
    });
    entered
        .recv_timeout(Duration::from_mins(1))
        .expect("the writer holds the value");
    let (took, counted_took) = counted(|| timed_end(None, Ending::default(), false));
    println!(
        "hung_update: the exit took {took:?} ({counted_took:?} counted), the flush {:?}",
        last_wait()
    );
    assert_eq!(last(), Some(Flushed::TimedOut));
    assert!(counted_took < LOOSE, "bounded: {counted_took:?} counted");
    if strict() {
        assert!(took <= PERSIST_FLUSH_BOUND + SLACK, "bounded: {took:?}");
    }
    assert_eq!(on_disk::<Other>(&dir.0), Some(Other { n: 1 }));
    std::mem::forget(store);
}

/// The app going to the background (it resigns active, or it hides) and
/// the window's being covered each start a pending save now, though the
/// store's quiet period is ten minutes. The controls: with no such event
/// the change is not saved meanwhile; nor when the window only loses the
/// keyboard (a sheet, a panel or another of the app's windows took it), nor
/// after the watch has dropped.
#[test]
fn the_background_or_being_covered_saves_now() {
    in_child("soon");
}

/// Sends `event` the way the runner's window handler does.
fn window_event(event: &winit::event::WindowEvent) {
    if crate::persist::saves_soon(event) {
        crate::persist::save_soon();
    }
}

/// Waits for `dir`'s store to hold `value`, after `what`.
fn saved_soon(what: &str, dir: &TempDir, value: &Other) {
    let mut running = Running::new();
    while on_disk::<Other>(&dir.0).as_ref() != Some(value) {
        assert!(running.poll() < NO_HURRY, "{what} did not save soon");
        thread::sleep(Duration::from_millis(5));
    }
}

/// `store.flush`, in short waits, for up to [`NO_HURRY`] of the test's own
/// running ([`Running`]): a stop of the test run while the save is under
/// way counts little of it. `Clean` after a wait that ran out of its slice
/// is the save that wait was for, ended between two waits: `Saved`.
fn flushed<T: Persisted>(store: &Store<T>) -> Flushed {
    let mut running = Running::new();
    let mut late = false;
    loop {
        match store.flush(Duration::from_millis(100)) {
            Flushed::TimedOut if running.poll() < NO_HURRY => late = true,
            Flushed::Clean if late => return Flushed::Saved,
            other => return other,
        }
    }
}

/// Checks, 300 ms after `what`, that `dir`'s store still holds `value`.
fn not_saved(what: &str, dir: &TempDir, value: Option<&Other>) {
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        on_disk::<Other>(&dir.0).as_ref(),
        value,
        "{what} saved the pending change"
    );
}

fn soon() {
    use kui_host::app::background::{Background, post};
    use winit::event::WindowEvent;

    let dir = TempDir::new("soon");
    let store = open::<Other>(&dir);
    store.set(Other { n: 1 });
    not_saved("nothing (the control)", &dir, None);
    window_event(&WindowEvent::Focused(false));
    not_saved("losing the keyboard", &dir, None);
    // The watch as the run makes it at launch.
    let watch = crate::persist::watch_background();
    if cfg!(target_os = "macos") {
        assert!(watch.is_some(), "no background watch with the session");
        post(Background::Deactivated);
        saved_soon("resigning active", &dir, &Other { n: 1 });
        store.set(Other { n: 2 });
        post(Background::Hidden);
        saved_soon("hiding", &dir, &Other { n: 2 });
    } else {
        assert!(watch.is_none(), "a background watch off macOS");
        store.set(Other { n: 2 });
    }
    store.set(Other { n: 3 });
    window_event(&WindowEvent::Occluded(true));
    saved_soon("being covered", &dir, &Other { n: 3 });
    // As the run's close drops it (by its place's end, not `drop(..)`: off
    // macOS the watch holds nothing, `clippy::drop_non_drop`).
    {
        let _dropped = watch;
    }
    store.set(Other { n: 4 });
    post(Background::Deactivated);
    not_saved(
        "resigning active after the watch dropped",
        &dir,
        Some(&Other { n: 3 }),
    );
}

/// Whether the save thread ran a pull: its scheduling class then.
static CLASS: AtomicU32 = AtomicU32::new(0);

/// The save thread runs at user-initiated QoS once the run installed its
/// hook; the control, with no hook, runs at its default class.
#[cfg(target_os = "macos")]
#[test]
fn the_save_thread_runs_at_user_initiated_qos() {
    in_child("class");
    in_child("class_control");
}

fn class(hooked: bool) {
    // The opener runs above user-initiated, so a save thread that took its
    // maker's class would read false.
    kui_frame::qos::set_current_thread_user_interactive().expect("the opener's class");
    if hooked {
        crate::persist::install_thread_hook();
    }
    let dir = TempDir::new("class");
    let pull: kui_persist::Pull<Other> = Box::new(|_| {
        let user_initiated = kui_frame::qos::current_thread_is_user_initiated();
        CLASS.store(1 + u32::from(user_initiated), Ordering::SeqCst);
    });
    let store = Store::<Other>::open_with_pull(&dir.0, waiting(), pull)
        .expect("open")
        .0;
    store.touch();
    assert_eq!(flushed(&store), Flushed::Saved);
    assert_eq!(CLASS.load(Ordering::SeqCst), 1 + u32::from(hooked));
}
