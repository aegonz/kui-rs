//! KUI never tears: every present waits for vsync on every display. No
//! code outside a test, in any crate of the workspace (each crate's `src`
//! and `build.rs`), selects a present mode that does not (`Immediate`,
//! `AutoNoVsync`, `FifoRelaxed`, and `AutoVsync`, which takes
//! `FifoRelaxed` where a platform has it) or writes a layer's display sync itself
//! (wgpu sets it from the present mode). The modes' definitions are not
//! selections: only a path to a variant (`PresentMode::Immediate`) is, or
//! a line that names `PresentMode` and a variant as a word (`use
//! wgpu::PresentMode::{Fifo, Immediate}`). Code under `#[cfg(test)]` and
//! the crates' `tests`, `benches` and `examples` directories may select
//! them, to test the modes.
//!
//! A tripwire, read line by line: it does not see a renamed import (`use
//! wgpu::PresentMode as Mode`), a mode built from a value, a path a macro
//! builds or one split across lines, display sync set by key-value coding,
//! or a `#[cfg(test)]` written other than alone at the start of its item;
//! braces in a string or char literal can end a skipped test item early
//! (which shows a test's selection, loudly) or late. The guard is kui-host's read-back of the layer's display sync,
//! which refuses the window or its presents (`SurfaceError::NotVsynced`,
//! `SlotOutcome::NotVsynced`).

use std::path::{Path, PathBuf};

/// What selects a mode that does not wait for vsync, or writes display
/// sync.
const SELECTIONS: [&str; 5] = [
    "PresentMode::Immediate",
    "PresentMode::AutoNoVsync",
    "PresentMode::FifoRelaxed",
    "PresentMode::AutoVsync",
    "setDisplaySyncEnabled",
];

/// The modes that do not always wait for vsync, as words.
const VARIANTS: [&str; 4] = ["Immediate", "AutoNoVsync", "FifoRelaxed", "AutoVsync"];

/// Whether a line of code (its comment cut) selects a mode that does not
/// wait for vsync, or writes display sync.
fn selects(code: &str) -> bool {
    SELECTIONS.iter().any(|selection| code.contains(selection))
        || (code.contains("PresentMode")
            && code
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|word| VARIANTS.contains(&word)))
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read a source directory") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|found| found == "rs") {
            out.push(path);
        }
    }
}

/// The line without its `//` comment.
fn code(line: &str) -> &str {
    line.find("//").map_or(line, |at| &line[..at])
}

/// Where a skipped `#[cfg(test)]` item stands.
#[derive(Clone, Copy)]
struct Skipping {
    /// Braces open in the item.
    braces: i64,
    /// Parentheses and brackets open before its body.
    nested: i64,
    /// Whether its body's brace has opened.
    opened: bool,
}

/// `text`'s lines outside the items under `#[cfg(test)]`, with their line
/// numbers. The attribute's own line is scanned past the attribute. An
/// item with a body ends where its braces close; one without (a `use`, a
/// field, a struct literal's field) ends at a `;` or `,` outside
/// parentheses and brackets, or where a `}` closes what holds it (that
/// line is kept).
fn outside_tests(text: &str) -> Vec<(usize, &str)> {
    let mut kept = Vec::new();
    let mut skipping: Option<Skipping> = None;
    for (index, line) in text.lines().enumerate() {
        let code = code(line);
        let rest = match skipping {
            Some(_) => code,
            None => match code.trim_start().strip_prefix("#[cfg(test)]") {
                Some(after) => {
                    skipping = Some(Skipping {
                        braces: 0,
                        nested: 0,
                        opened: false,
                    });
                    after
                }
                None => {
                    kept.push((index + 1, code));
                    continue;
                }
            },
        };
        let Some(mut item) = skipping else {
            continue;
        };
        let mut ended = None;
        for c in rest.chars() {
            match (c, item.opened) {
                ('{', _) => {
                    item.braces += 1;
                    item.opened = true;
                }
                ('}', true) => {
                    item.braces -= 1;
                    if item.braces == 0 {
                        ended = Some(false);
                        break;
                    }
                }
                // The attribute was on the last of its holder's elements.
                ('}', false) => {
                    ended = Some(true);
                    break;
                }
                ('(' | '[', false) => item.nested += 1,
                (')' | ']', false) => item.nested -= 1,
                (';' | ',', false) if item.nested == 0 => {
                    ended = Some(false);
                    break;
                }
                _ => {}
            }
        }
        match ended {
            Some(keep) => {
                skipping = None;
                if keep {
                    kept.push((index + 1, code));
                }
            }
            None => skipping = Some(item),
        }
    }
    kept
}

#[test]
fn no_code_selects_a_present_mode_that_does_not_wait_for_vsync() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates).expect("read the crates") {
        let root = entry.expect("a crate").path();
        let src = root.join("src");
        if src.is_dir() {
            sources(&src, &mut files);
        }
        let build = root.join("build.rs");
        if build.is_file() {
            files.push(build);
        }
    }
    assert!(
        files.len() > 100,
        "the gate found the sources ({})",
        files.len()
    );
    let mut offenders = Vec::new();
    let mut seen_in_tests = 0;
    for path in &files {
        let text = std::fs::read_to_string(path).expect("read a source file");
        let kept = outside_tests(&text);
        let mut selecting = 0;
        for (number, code) in &kept {
            if selects(code) {
                offenders.push(format!("{}:{number}: {}", path.display(), code.trim()));
                selecting += 1;
            }
        }
        seen_in_tests += text.lines().filter(|line| selects(code(line))).count() - selecting;
    }
    assert!(
        offenders.is_empty(),
        "KUI never tears: a present mode that does not wait for vsync, outside a test:\n{}",
        offenders.join("\n")
    );
    // kui-host's surface tests select Immediate to test the read-back of
    // display sync: the gate sees them and lets them be.
    assert!(
        seen_in_tests > 0,
        "the gate saw the tests' own selections ({seen_in_tests})"
    );
}

#[test]
fn the_gate_skips_test_items_and_keeps_the_rest() {
    let text = "fn a() { x(PresentMode::Fifo); }
#[cfg(test)]
mod tests {
    fn b() {
        y(PresentMode::Immediate);
    }
}
fn c() { z(PresentMode::Immediate); } // after the tests
#[cfg(test)]
use something::PresentMode::Immediate;
fn d() {}";
    let kept: Vec<usize> = outside_tests(text).iter().map(|(n, _)| *n).collect();
    assert_eq!(kept, [1, 8, 11]);
}

/// Test-only fields, struct literal fields, one-line items and helpers
/// with several parameters end where they end, so the code after them is
/// read, a field after a test-only field too (the `kui-frame` case).
#[test]
fn the_gate_ends_each_kind_of_test_item() {
    let text = "struct S {
    a: u8,
    #[cfg(test)]
    seen: Seen,
    b: u8,
}
fn new() -> S {
    S {
        a: 1,
        #[cfg(test)]
        seen: Seen::default(),
        b: 2,
    }
}
fn kept() {}
#[cfg(test)] use x::y;
fn kept_too() {}
#[cfg(test)] mod tests {
    fn t() {}
}
#[cfg(test)]
fn helper(a: u8, b: [u8; 2]) -> u8 {
    a
}
struct T {
    #[cfg(test)]
    last: u8
}
fn end() {}";
    let kept: Vec<usize> = outside_tests(text).iter().map(|(n, _)| *n).collect();
    assert_eq!(kept, [1, 2, 5, 6, 7, 8, 9, 12, 13, 14, 15, 17, 25, 28, 29]);
}

#[test]
fn the_gate_sees_paths_and_imports_not_definitions() {
    let selecting = [
        "surface.present_mode = PresentMode::Immediate;",
        "let mode = wgpu::PresentMode::AutoNoVsync;",
        "mode: PresentMode::FifoRelaxed,",
        "use wgpu::PresentMode::Immediate;",
        "use wgpu::PresentMode::{Fifo, FifoRelaxed};",
        "present_mode: wgpu::PresentMode::AutoVsync,",
        "let _: () = msg_send![layer, setDisplaySyncEnabled: false];",
    ];
    let not_selecting = [
        "present_mode: PresentMode::Fifo,",
        "use wgpu::PresentMode;",
        "Immediate,",
        "let immediate = PresentMode::Fifo; // not Immediate",
        "let ImmediateMode = 1;",
    ];
    for line in selecting {
        assert!(selects(code(line)), "{line}");
    }
    for line in not_selecting {
        assert!(!selects(code(line)), "{line}");
    }
}
