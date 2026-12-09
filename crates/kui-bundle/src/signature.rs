//! A signature's code hash (CDHash), read with `codesign -d`.
//!
//! An ad hoc signature names the code by it: the Keychain's access lists
//! know a build by it, and the launch record names the code it judged with
//! it.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::Error;
use crate::bundle::CODESIGN;

/// The CDHash of the bundle or binary at `path`.
pub fn cdhash_of_path(path: &Path) -> Result<String, Error> {
    cdhash(path_argument(path))
}

/// The CDHash of the code `pid` runs, once `codesign --verify` has said
/// the file on disk is that code.
///
/// `codesign -d <pid>` prints the signature of the file now at the
/// process's path, not of what the process loaded: a file replaced under a
/// running process gives the new file's hash. `--verify <pid>` compares the
/// two and fails then ("the code on disk does not match what is running"),
/// so the hash is read first and confirmed after.
pub fn launched_cdhash(pid: u32) -> Result<String, Error> {
    let hash = cdhash(pid.to_string().into())?;
    let output = Command::new(CODESIGN)
        .arg("--verify")
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::io("running codesign --verify", e))?;
    if output.status.success() {
        Ok(hash)
    } else {
        Err(Error::Tool {
            what: format!("codesign --verify {pid}"),
            detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// `path` as `codesign` must be given it: codesign takes an argument that
/// starts with a digit as a pid, so a relative path gets `./` before it.
pub fn path_argument(path: &Path) -> OsString {
    if path.is_absolute() {
        path.as_os_str().to_owned()
    } else {
        Path::new(".").join(path).into_os_string()
    }
}

/// `codesign -d -vvv <code>`'s CDHash: `code` is a path or a pid.
fn cdhash(code: OsString) -> Result<String, Error> {
    let output = Command::new(CODESIGN)
        .args(["-d", "-vvv"])
        .arg(&code)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error::io("running codesign -d", e))?;
    // `codesign -d` writes its details on stderr.
    let details = String::from_utf8_lossy(&output.stderr);
    cdhash_in(&details)
        .map(str::to_owned)
        .ok_or_else(|| Error::Tool {
            what: format!("codesign -d {}", code.to_string_lossy()),
            detail: details.trim().to_owned(),
        })
}

/// The hash on the `CDHash=` line of `codesign -d -vvv`'s details: hex
/// digits only, else none.
pub fn cdhash_in(details: &str) -> Option<&str> {
    details
        .lines()
        .find_map(|line| line.strip_prefix("CDHash="))
        .map(str::trim)
        .filter(|hash| !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{cdhash_in, path_argument};

    /// The `CDHash=` line, not the candidate lines before it; nothing when
    /// the line is missing or not hex (an unsigned file's details).
    #[test]
    fn reads_the_cdhash_line() {
        let details = "Executable=/b/A.app/Contents/MacOS/a\n\
                       CodeDirectory v=20400 size=1261 flags=0x2(adhoc) hashes=33+3\n\
                       CandidateCDHash sha256=5349f15f7202503288577c1c530d17c83d969362\n\
                       CDHash=5349f15f7202503288577c1c530d17c83d969362\n\
                       Signature=adhoc\n";
        assert_eq!(
            cdhash_in(details),
            Some("5349f15f7202503288577c1c530d17c83d969362")
        );
        assert_eq!(cdhash_in("/b/a: code object is not signed at all\n"), None);
        assert_eq!(cdhash_in("CDHash=\n"), None);
        assert_eq!(cdhash_in("CDHash=not hex\n"), None);
    }

    /// A relative path is never taken for a pid: it gets `./` before it.
    #[test]
    fn a_relative_path_is_never_a_pid() {
        assert_eq!(path_argument(Path::new("9dir/a")), "./9dir/a");
        assert_eq!(path_argument(Path::new("/b/9.app")), "/b/9.app");
    }

    /// The launched code's hash is the signed file's while the file is
    /// unchanged; once the file is replaced under the running process, it
    /// is not read (the error names the mismatch), and a pid that is gone
    /// gives an error. The process is a copy of this test binary in a
    /// folder of its own (a copy of a system binary is not allowed to run),
    /// so no other process can be taken for it.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_launched_hash_is_read_only_while_the_file_is_the_running_code() {
        let dir = std::env::temp_dir().join(format!("kui-bundle-signature-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a folder");
        let copy = dir.join("sleeper");
        std::fs::copy(std::env::current_exe().expect("this test's path"), &copy).expect("a copy");
        let signed = super::cdhash_of_path(&copy).expect("the linker signs ad hoc");
        let mut child = crate::test_process::sleeper(&copy, 10_000)
            .spawn()
            .expect("the copy starts");
        let pid = child.id();
        let running = super::launched_cdhash(pid);
        // Another signed file, moved over the running one.
        let other = dir.join("other");
        std::fs::copy("/usr/bin/true", &other).expect("a copy of another program");
        std::fs::rename(&other, &copy).expect("replaced");
        let replaced = super::launched_cdhash(pid);
        let _ = child.kill();
        let _ = child.wait();
        let gone = super::launched_cdhash(pid);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(running.expect("the running copy"), signed);
        let replaced = replaced
            .expect_err("the file is not the running code")
            .to_string();
        assert!(
            replaced.contains("does not match what is running"),
            "{replaced}"
        );
        assert!(gone.is_err(), "{gone:?}");
    }
}
