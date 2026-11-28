//! The source gate (k-design §6 B3, B7, R13.4), on kui-tokio's own source:
//! - **No lock and no runtime of its own.** `src/` names no `Mutex`,
//!   `RwLock`, `Condvar`, `OnceLock` or `Barrier`, calls no `.lock(`,
//!   `thread::park` or `block_on`, and builds no runtime (`Runtime::new`,
//!   `Builder::new_`).
//! - **No blocking push.** Only `send.rs` holds a window inbox's producer
//!   end, and it never calls the inbox's blocking `push` or `push_with`.
//! - **The lost-wake pair stays two read-modify-writes** (R13.4).
//!   `outbox/waker.rs` has no `compare_exchange`, no plain `store`, and no
//!   plain `load` but the `notify_by_load` mutant's (the line right under its
//!   `cfg!`). A failed compare-and-swap is only a load, which loom cannot see
//!   as one, and the floor builds the loom models without running them, so
//!   this rule is checked here.
//!
//! Comments are left out of the scan (a doc may name what the code must
//! not do). Each rule has a planted control: the same scan over a line that
//! breaks it must find it, so an empty finding is a reading.

use std::path::{Path, PathBuf};

fn src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Every `.rs` file under `dir`, sorted.
fn sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read a source directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// `source`'s code lines (comments and doc comments dropped), numbered.
fn code(source: &str) -> impl Iterator<Item = (usize, &str)> {
    source.lines().enumerate().filter_map(|(i, line)| {
        let code = line.split("//").next().unwrap_or_default();
        (!code.trim().is_empty()).then_some((i + 1, code))
    })
}

/// The lines of `source` whose code names any of `banned`.
fn findings(source: &str, banned: &[&str]) -> Vec<String> {
    code(source)
        .filter_map(|(n, line)| {
            banned
                .iter()
                .find(|word| line.contains(**word))
                .map(|word| format!("{n}: `{word}` in `{}`", line.trim()))
        })
        .collect()
}

const LOCKS_AND_RUNTIMES: &[&str] = &[
    "Mutex",
    "RwLock",
    "Condvar",
    "OnceLock",
    "Barrier",
    ".lock(",
    "thread::park",
    "block_on",
    "Runtime::new",
    "Builder::new_",
];

const BLOCKING_PUSH: &[&str] = &[".push(", ".push_with("];

const WAKER_LOADS: &[&str] = &["compare_exchange", ".store("];

/// The one mutant whose plain load `waker.rs` may hold.
const LOAD_MUTANT: &str = "cfg!(loom_mutant = \"notify_by_load\")";

/// The lines of `source` with a plain `.load(` whose code line above is not
/// the `notify_by_load` mutant's `cfg!`.
fn unguarded_loads(source: &str) -> Vec<String> {
    let lines: Vec<(usize, &str)> = code(source).collect();
    lines
        .iter()
        .enumerate()
        .filter(|(_, (_, line))| line.contains(".load("))
        .filter(|(i, _)| {
            i.checked_sub(1)
                .is_none_or(|above| !lines[above].1.contains(LOAD_MUTANT))
        })
        .map(|(_, (n, line))| format!("{n}: a plain load in `{}`", line.trim()))
        .collect()
}

#[test]
fn no_source_file_takes_a_lock_or_builds_a_runtime() {
    let files = sources(&src());
    assert!(files.len() >= 8, "the scan found {} files", files.len());
    let mut hits = Vec::new();
    for file in &files {
        let source = std::fs::read_to_string(file).expect("read a source file");
        for hit in findings(&source, LOCKS_AND_RUNTIMES) {
            hits.push(format!("{}:{hit}", file.display()));
        }
    }
    assert!(
        hits.is_empty(),
        "kui-tokio's source takes a lock or builds a runtime:\n{}",
        hits.join("\n")
    );
}

#[test]
fn only_the_sender_holds_an_inbox_end_and_it_never_pushes_blocking() {
    let mut holders = Vec::new();
    for file in sources(&src()) {
        let source = std::fs::read_to_string(&file).expect("read a source file");
        if code(&source).any(|(_, line)| line.contains("InboxTx")) {
            holders.push(
                file.file_name()
                    .expect("a file")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    assert_eq!(holders, ["send.rs"], "the files that hold an `InboxTx`");
    let send = std::fs::read_to_string(src().join("send.rs")).expect("read send.rs");
    let hits = findings(&send, BLOCKING_PUSH);
    assert!(
        hits.is_empty(),
        "send.rs calls a blocking push:\n{}",
        hits.join("\n")
    );
}

#[test]
fn the_waker_word_has_no_compare_and_no_plain_store() {
    let waker = std::fs::read_to_string(src().join("outbox/waker.rs")).expect("read waker.rs");
    assert!(
        code(&waker).any(|(_, line)| line.contains("fetch_or(NOTIFIED")),
        "control: the scan reads the waker's code"
    );
    let mut hits = findings(&waker, WAKER_LOADS);
    hits.extend(unguarded_loads(&waker));
    assert!(hits.is_empty(), "outbox/waker.rs:\n{}", hits.join("\n"));
    assert_eq!(
        code(&waker)
            .filter(|(_, line)| line.contains(".load("))
            .count(),
        1,
        "control: the scan sees the mutant's one load"
    );
}

/// The load rule's controls: a plain load is found, and the mutant's is
/// not.
#[test]
fn control_the_load_scan_finds_a_plain_load_and_spares_the_mutants() {
    let plain = "    let seen = self.state.load(Ordering::Acquire);";
    assert_eq!(unguarded_loads(plain).len(), 1, "missed: {plain}");
    let other_mutant =
        format!("        if cfg!(loom_mutant = \"wake_before_publish\") {{\n{plain}");
    assert_eq!(
        unguarded_loads(&other_mutant).len(),
        1,
        "another mutant's cfg spared a load"
    );
    let guarded = format!("        if {LOAD_MUTANT} {{\n{plain}");
    assert!(
        unguarded_loads(&guarded).is_empty(),
        "the mutant's load counted"
    );
    assert!(
        unguarded_loads(&format!("    // {}", plain.trim())).is_empty(),
        "a comment counted"
    );
}

/// The planted controls: each rule's scan finds a line that breaks it, and
/// skips the same words in a comment.
#[test]
fn control_each_scan_finds_a_planted_line() {
    let planted = [
        (
            LOCKS_AND_RUNTIMES,
            "    let guard = state.lock::<Mutex<u8>>();",
        ),
        (LOCKS_AND_RUNTIMES, "    handle.block_on(future);"),
        (
            LOCKS_AND_RUNTIMES,
            "    let rt = tokio::runtime::Builder::new_current_thread();",
        ),
        (LOCKS_AND_RUNTIMES, "    let guard = self.state.lock();"),
        (
            LOCKS_AND_RUNTIMES,
            "    static ONCE: OnceLock<u8> = OnceLock::new();",
        ),
        (LOCKS_AND_RUNTIMES, "    std::thread::park();"),
        (BLOCKING_PUSH, "        self.tx.push(event)?;"),
        (BLOCKING_PUSH, "        self.tx.push_with(fill)?;"),
        (
            WAKER_LOADS,
            "        self.state.compare_exchange(0, 1, AcqRel, Relaxed);",
        ),
        (
            WAKER_LOADS,
            "        self.state.store(REGISTERED, Release);",
        ),
    ];
    for (rule, line) in planted {
        assert_eq!(findings(line, rule).len(), 1, "missed: {line}");
        let commented = format!("    // {}", line.trim());
        assert!(
            findings(&commented, rule).is_empty(),
            "a comment counted: {commented}"
        );
    }
}
