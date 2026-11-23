//! Source gates: `unsafe` lives only in the mapped-upload module, each use
//! with its safety argument; no shader names a binding number by hand (they
//! come from `kui-records`' typed declarations); and every queue submit,
//! device poll and surface configure goes through `DeviceShared`, under its
//! maintain lock.

use std::path::{Path, PathBuf};

/// The one module allowed `unsafe`.
const MAPPED: &str = "src/upload/mapped.rs";
/// The one module that submits to the queue, polls the device and
/// configures a surface itself.
const DEVICE: &str = "src/device.rs";

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read the source tree") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            sources(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// Every file under `src`, by path relative to the crate.
fn files() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = Vec::new();
    sources(&root.join("src"), &mut paths);
    paths.sort();
    let files: Vec<_> = paths
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).expect("read a source file");
            let relative = path
                .strip_prefix(root)
                .expect("under the crate")
                .to_string_lossy();
            (relative.replace('\\', "/"), text)
        })
        .collect();
    assert!(
        files.len() > 10,
        "the gate found the sources ({} files)",
        files.len()
    );
    files
}

fn has_extension(path: &str, extension: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|found| found == extension)
}

/// The line without its `//` comment.
fn code(line: &str) -> &str {
    line.find("//").map_or(line, |at| &line[..at])
}

/// Whether `code` uses the `unsafe` keyword (not `unsafe_code`).
fn uses_unsafe(code: &str) -> bool {
    code.match_indices("unsafe").any(|(at, _)| {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let before = code[..at].chars().next_back().is_none_or(|c| !word(c));
        let after = code[at + "unsafe".len()..]
            .chars()
            .next()
            .is_none_or(|c| !word(c));
        before && after
    })
}

/// Whether line `index` carries, or sits right under, a `// SAFETY:` comment.
fn has_safety_argument(lines: &[&str], index: usize) -> bool {
    if lines[index].contains("// SAFETY:") {
        return true;
    }
    lines[..index]
        .iter()
        .rev()
        .take_while(|line| line.trim_start().starts_with("//"))
        .any(|line| line.contains("// SAFETY:"))
}

#[test]
fn unsafe_stays_in_mapped() {
    let mut offenders = Vec::new();
    let mut in_mapped = 0;
    for (path, text) in files().iter().filter(|(path, _)| has_extension(path, "rs")) {
        let lines: Vec<&str> = text.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            let place = format!("{path}:{}", index + 1);
            let opts_in = code(line).contains("allow(unsafe_code)")
                || code(line).contains("expect(unsafe_code)");
            if opts_in && path != MAPPED {
                offenders.push(format!("{place}: allows unsafe code outside {MAPPED}"));
            }
            if !uses_unsafe(code(line)) {
                continue;
            }
            if path != MAPPED {
                offenders.push(format!("{place}: `unsafe` outside {MAPPED}"));
            } else if has_safety_argument(&lines, index) {
                in_mapped += 1;
            } else {
                offenders.push(format!("{place}: `unsafe` without a `// SAFETY:` argument"));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "unsafe gate:\n{}",
        offenders.join("\n")
    );
    assert!(
        in_mapped >= 5,
        "the gate saw the mapped module's unsafe uses ({in_mapped})"
    );
    let files = files();
    let text = |name: &str| {
        &files
            .iter()
            .find(|(path, _)| path == name)
            .expect("a known file")
            .1
    };
    assert!(
        text("src/lib.rs").contains("#![deny(unsafe_code)]"),
        "lib.rs denies unsafe code"
    );
    assert!(
        text(MAPPED).contains("#![allow(unsafe_code)]"),
        "{MAPPED} opts in by name"
    );
}

#[test]
fn shaders_name_no_binding_numbers() {
    let files = files();
    let shaders: Vec<_> = files
        .iter()
        .filter(|(path, _)| has_extension(path, "wgsl"))
        .collect();
    assert!(
        shaders.len() >= 2,
        "the gate found the shaders ({})",
        shaders.len()
    );
    let mut offenders = Vec::new();
    for (path, text) in &files {
        for (index, line) in text.lines().enumerate() {
            if line.contains("@binding") || line.contains("@group") {
                offenders.push(format!("{path}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "bindings are declared once, in kui-records' BINDINGS_WGSL; a shader names none:\n{}",
        offenders.join("\n")
    );
}

/// The calls on a raw queue, device or surface in `code`: `.submit(` or
/// `.poll(` right after `queue`, `queue()`, `device` or `device()`, and
/// `.configure(` right after `surface` or `surface()`.
fn raw_calls(code: &str) -> usize {
    let on = |call: &str, receivers: &[&str]| {
        code.match_indices(call)
            .filter(|&(at, _)| {
                let before = &code[..at];
                receivers.iter().any(|receiver| before.ends_with(receiver))
            })
            .count()
    };
    let queue_or_device = ["queue", "queue()", "device", "device()"];
    on(".submit(", &queue_or_device)
        + on(".poll(", &queue_or_device)
        + on(".configure(", &["surface", "surface()"])
}

#[test]
fn submits_polls_and_configures_go_through_device_shared() {
    let mut offenders = Vec::new();
    let mut in_device = 0;
    for (path, text) in files().iter().filter(|(path, _)| has_extension(path, "rs")) {
        for (index, line) in text.lines().enumerate() {
            let calls = raw_calls(code(line));
            if calls == 0 {
                continue;
            }
            if path == DEVICE {
                in_device += calls;
            } else {
                offenders.push(format!("{path}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "submit, poll and configure through DeviceShared (its maintain lock):\n{}",
        offenders.join("\n")
    );
    assert!(
        in_device >= 3,
        "the gate saw {DEVICE}'s own submit, poll and configure ({in_device})"
    );
}
