//! File modes: the user's alone, whatever the folder's own mode.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::{Prefs, TempDir, open, plant, prefs, save};

fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

/// A folder the store makes is 0700.
#[test]
fn a_new_folder_is_private() {
    let dir = TempDir::new("new-folder");
    let nested = dir.path().join("app");
    let _store = crate::Store::<Prefs>::open(&nested, crate::StoreOptions::default())
        .expect("open the store");
    assert_eq!(mode(&nested), 0o700);
}

/// In a folder that already exists as 0755, every file a store writes is
/// 0600: the file, its `.bak` and the lock file. The folder keeps its own
/// mode. The control: a file planted with the default mode in the same
/// folder reads 0644 under the usual umask, so the folder does not force
/// the mode by itself.
#[test]
fn files_are_private() {
    let dir = TempDir::new("files");
    fs::create_dir_all(dir.path()).expect("make the folder");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).expect("chmod");
    plant(&dir, "control", b"x");
    // Under a private umask (077) the control is 0600 too and proves
    // nothing; the store's files must still be 0600.
    let planted = mode(&dir.file("control"));
    if planted == 0o600 {
        eprintln!("files_are_private: the umask is private, so the control proves nothing");
    }
    {
        let (store, _) = open::<Prefs>(&dir);
        save(&store, prefs("dark", 12));
        save(&store, prefs("dark", 14));
    }
    for name in ["prefs.json", "prefs.json.bak", ".kui-persist.lock"] {
        assert_eq!(mode(&dir.file(name)), 0o600, "{name}");
    }
    assert_eq!(mode(dir.path()), 0o755);
}
