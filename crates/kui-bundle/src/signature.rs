//! A signature's code hash (CDHash), read with `codesign -d`.
//!
//! An ad hoc signature names the code by it: the Keychain's access lists
//! know a build by it, and the launch record names the code it judged with
//! it.

use std::ffi::OsStr;
use std::process::{Command, Stdio};

use crate::Error;
use crate::bundle::CODESIGN;

/// The CDHash of `code`: a bundle's or a binary's path, or a running
/// process's pid (`codesign -d` takes either).
pub fn cdhash(code: impl AsRef<OsStr>) -> Result<String, Error> {
    let code = code.as_ref();
    let output = Command::new(CODESIGN)
        .args(["-d", "-vvv"])
        .arg(code)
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
    use super::cdhash_in;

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

    /// A signed binary on this machine, by path and as a running process:
    /// `/bin/sleep`, which the system signs. (Its on-disk and running
    /// CDHashes may differ: a universal binary has one per slice.)
    #[cfg(target_os = "macos")]
    #[test]
    fn reads_a_path_and_a_running_pid() {
        let on_disk = super::cdhash("/bin/sleep").expect("signed");
        assert_eq!(on_disk.len(), 40, "{on_disk}");
        let mut sleep = std::process::Command::new("/bin/sleep")
            .arg("5")
            .spawn()
            .expect("sleep starts");
        let running = super::cdhash(sleep.id().to_string());
        let _ = sleep.kill();
        let _ = sleep.wait();
        assert_eq!(running.expect("a running pid").len(), 40);
        let gone = super::cdhash(sleep.id().to_string());
        assert!(gone.is_err(), "{gone:?}");
    }
}
