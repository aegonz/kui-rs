//! The write protocol's helpers: which errors mean "no hard links", and the
//! copy that stands in for a link.

use std::io;

use super::{TempDir, bytes, plant};
use crate::write::{copy_aside, no_links};

/// A volume refusing hard links answers "unsupported" or "not permitted":
/// FAT and exFAT on macOS give `ENOTSUP` (45), which std reads as
/// uncategorized. The control: "exists" and "not found" are not such a
/// refusal.
#[test]
fn which_errors_mean_no_hard_links() {
    #[cfg(target_vendor = "apple")]
    assert!(no_links(&io::Error::from_raw_os_error(45)));
    assert!(no_links(&io::Error::from(io::ErrorKind::Unsupported)));
    assert!(no_links(&io::Error::from(io::ErrorKind::PermissionDenied)));
    assert!(!no_links(&io::Error::from(io::ErrorKind::AlreadyExists)));
    assert!(!no_links(&io::Error::from(io::ErrorKind::NotFound)));
}

/// The copy that keeps a migrated original where links are refused is whole
/// or absent: it lands complete, a stale partial copy is replaced, an
/// existing original is kept as it is, and a failed copy leaves nothing.
#[test]
fn the_copy_fallback_is_whole_or_absent() {
    let dir = TempDir::new("copy-aside");
    plant(&dir, "layout.json", b"the original");
    plant(&dir, "layout.v1.json.tmp", b"the orig");
    let source = dir.file("layout.json");
    let target = dir.file("layout.v1.json");
    copy_aside(&source, &target, ".tmp").expect("copy");
    assert_eq!(bytes(&dir, "layout.v1.json"), b"the original");
    assert!(!dir.file("layout.v1.json.tmp").exists());

    plant(&dir, "layout.json", b"a later file");
    let kept = copy_aside(&source, &target, ".tmp");
    assert_eq!(
        kept.map_err(|e| e.kind()),
        Err(io::ErrorKind::AlreadyExists)
    );
    assert_eq!(bytes(&dir, "layout.v1.json"), b"the original");
    assert!(!dir.file("layout.v1.json.tmp").exists());

    let gone = copy_aside(
        &dir.file("missing.json"),
        &dir.file("missing.v1.json"),
        ".tmp",
    );
    assert_eq!(gone.map_err(|e| e.kind()), Err(io::ErrorKind::NotFound));
    assert_eq!(dir.listing(), ["layout.json", "layout.v1.json"]);
}
