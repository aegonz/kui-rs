//! A source gate on the held path (F-497 bar 1, S1's source half): the
//! bodies a held wake runs and the scope's open, flush and end call no
//! lock, allocate nothing, touch no atomic, read no clock and make no
//! system call, by token. These are the costs too small for a timing bar
//! to see. The machine-code gate on the release build (lane K's S1 tool)
//! is the check of record: it sees what inlining brings in. This one is
//! the cheap check every test run makes.
//!
//! Scanned: in `src/wake_defer.rs`, the bodies of `Held::hold`,
//! `Held::drain`, `wake`, `scope`, `flush_if`, `Scope::flush` and both
//! `Drop` impls, and the counting the `metrics` feature adds to them
//! (`Held::count`, `Scope::end_as`, F-584); in `src/frame_path.rs`,
//! `FramePath::current`, which `hold` calls. Comments are not code. Each
//! scan has a control: every body is found and non-empty, and a planted
//! line in a body is caught.

use std::path::Path;

/// Tokens no held-path body may hold: locks, heap types, atomics and
/// fences, clocks, threads, system calls and formatting.
const BANNED: &[&str] = &[
    "Mutex",
    "RwLock",
    "Condvar",
    ".lock(",
    "OnceLock",
    "LazyLock",
    "Barrier",
    "Vec",
    "vec!",
    "Box",
    "String",
    "format!",
    "print",
    "Arc",
    "Rc<",
    "Rc::",
    "RefCell",
    "Atomic",
    "Ordering",
    "SeqCst",
    "fence(",
    "fetch_",
    "compare_exchange",
    ".load(",
    ".store(",
    "Instant",
    "SystemTime",
    "thread::",
    "park",
    "libc",
    "mach_",
    "syscall",
    "tracing",
];

/// The bodies scanned: (file, the line that opens the body).
const BODIES: &[(&str, &str)] = &[
    (
        "wake_defer.rs",
        "    fn hold(&self, waker: Waker) -> Option<Waker> {",
    ),
    ("wake_defer.rs", "    fn drain(&self) -> bool {"),
    ("wake_defer.rs", "impl Drop for Rest<'_> {"),
    ("wake_defer.rs", "pub fn wake(waker: Waker) {"),
    ("wake_defer.rs", "pub fn scope() -> Scope {"),
    (
        "wake_defer.rs",
        "pub fn flush_if(room: impl FnOnce(usize) -> bool) -> bool {",
    ),
    ("wake_defer.rs", "    pub fn flush(&self) -> bool {"),
    ("wake_defer.rs", "impl Drop for Scope {"),
    ("wake_defer.rs", "    fn count(&self, exit: Exit) {"),
    ("wake_defer.rs", "    pub fn end_as(&self, exit: Exit) {"),
    ("frame_path.rs", "    pub fn current() -> Option<Self> {"),
];

fn source(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(file);
    std::fs::read_to_string(path).expect("read a source file")
}

/// The code of the body opened by `opening` in `source`, comments cut, as
/// `(line number, code)`: from its line to the brace that closes it.
fn body<'a>(source: &'a str, opening: &str) -> Vec<(usize, &'a str)> {
    let mut lines = source.lines().enumerate();
    let Some(first) = lines.by_ref().find(|(_, line)| *line == opening) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let (mut opened, mut closed) = (0_usize, 0_usize);
    for (n, line) in std::iter::once(first).chain(lines) {
        let code = line.split("//").next().unwrap_or_default();
        opened += code.matches('{').count();
        closed += code.matches('}').count();
        out.push((n + 1, code));
        if opened == closed {
            break;
        }
    }
    out
}

/// The banned tokens in `code`, as findings.
fn findings(code: &[(usize, &str)]) -> Vec<String> {
    code.iter()
        .flat_map(|&(n, line)| {
            BANNED
                .iter()
                .filter(move |token| line.contains(*token))
                .map(move |token| format!("{n}: `{token}` in `{}`", line.trim()))
        })
        .collect()
}

#[test]
fn the_held_path_holds_no_lock_heap_atomic_clock_or_system_call() {
    let mut hits = Vec::new();
    for &(file, opening) in BODIES {
        let source = source(file);
        let code = body(&source, opening);
        assert!(
            code.len() >= 3,
            "control: the body opened by `{opening}` in {file} was not found"
        );
        hits.extend(
            findings(&code)
                .into_iter()
                .map(|hit| format!("{file}:{hit}")),
        );
    }
    assert!(hits.is_empty(), "the held path:\n{}", hits.join("\n"));
}

#[test]
fn control_a_planted_line_in_a_body_is_caught_and_a_comment_is_not() {
    let opening = "    fn hold(&self, waker: Waker) -> Option<Waker> {";
    let planted = [
        "        STATE.fetch_or(USED, Ordering::Relaxed);",
        "        let _guard = LOCK.lock();",
        "        let _list: Vec<u8> = Vec::new();",
        "        let _now = std::time::Instant::now();",
        "        let _seen = STATE.load(Ordering::Relaxed);",
        "        std::sync::atomic::fence(Ordering::SeqCst);",
        "        let _me = std::thread::current();",
    ];
    for line in planted {
        let source = format!("{opening}\n{line}\n        None\n    }}\n");
        assert!(
            !findings(&body(&source, opening)).is_empty(),
            "missed: {line}"
        );
        let commented = format!(
            "{opening}\n        // {}\n        None\n    }}\n",
            line.trim()
        );
        assert!(
            findings(&body(&commented, opening)).is_empty(),
            "a comment counted: {line}"
        );
    }
    // The body ends at its closing brace: a line after it is not scanned.
    let after =
        format!("{opening}\n        None\n    }}\nstatic LOCK: Mutex<()> = Mutex::new(());\n");
    assert!(findings(&body(&after, opening)).is_empty());
}
