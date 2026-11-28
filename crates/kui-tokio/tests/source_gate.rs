//! The source gate (k-design §6 B3, B7, R13.4), on kui-tokio's own source:
//! - **No lock and no runtime of its own.** `src/` names no `Mutex`,
//!   `RwLock` or `Condvar`, calls no `block_on`, and builds no runtime
//!   (`Runtime::new`, `Builder::new_`).
//! - **No blocking push.** Only `send.rs` holds a window inbox's producer
//!   end, and it never calls the inbox's blocking `push` or `push_with`.
//! - **The lost-wake pair stays two read-modify-writes** (R13.4).
//!   `outbox/waker.rs` has no `compare_exchange` and no plain `store`: a
//!   failed compare-and-swap is only a load, which loom cannot see as one, so
//!   this rule is checked here, not by a mutant.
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
    "block_on",
    "Runtime::new",
    "Builder::new_",
];

const BLOCKING_PUSH: &[&str] = &[".push(", ".push_with("];

const WAKER_LOADS: &[&str] = &["compare_exchange", ".store("];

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
    let hits = findings(&waker, WAKER_LOADS);
    assert!(hits.is_empty(), "outbox/waker.rs:\n{}", hits.join("\n"));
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
