//! The app's identity (F-717; host-seam note §3.3 and §5).
//!
//! The id the OS knows the app by, the name a person sees, and its own
//! data folder. Read once per process, on any thread ([`identity`]); every
//! reader (the Keychain's default service, the stores' folder) gets the
//! same answer.
//!
//! The executor carries it: the system executor carries the process's
//! (`ProcessExecutor::system`), and a headless or test executor (and the
//! fake host) a scratch one ([`AppIdentity::scratch`]), whose data folder
//! is a fresh path under the temporary folder, so a test never reads or
//! writes the app's real data.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

/// The app's identity ([`identity`], `HostHandle::identity`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIdentity {
    id: String,
    name: String,
    data_dir: Option<PathBuf>,
}

impl AppIdentity {
    /// An identity for a headless run or a test: id
    /// `dev.kui.test.<binary>`, named after the binary, with a data folder
    /// of its own under the system's temporary folder, a new one at each
    /// call. Nothing makes that folder here; a store opened in it makes
    /// it, as in the app's real one. Its name carries the process id, the
    /// time of the process's first scratch identity and a count, so a
    /// folder left by an earlier process (with the same id) is never used
    /// again.
    #[must_use]
    pub fn scratch() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        static STARTED: OnceLock<u128> = OnceLock::new();
        let started = *STARTED.get_or_init(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos())
        });
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let binary = binary();
        let id = format!("dev.kui.test.{binary}");
        let base = std::env::temp_dir().join(format!(
            "kui-scratch-{}-{started:x}-{n}",
            std::process::id()
        ));
        Self {
            data_dir: data_dir_in(Some(base), &id),
            id,
            name: binary,
        }
    }

    /// The id: the bundle's identifier, or `dev.kui.<binary name>`.
    ///
    /// The bundle's is its `CFBundleIdentifier`; a run with no bundle
    /// (`cargo run`, a test binary) is named after its binary. It is the
    /// Keychain's default service.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The name a person sees, never empty.
    ///
    /// The bundle's display name, else its name, else the process's name,
    /// else the binary's. A new Keychain item's label.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The app's own data folder: `<Application Support>/<id>`.
    ///
    /// That is `~/Library/Application Support/<id>`, and inside the app's
    /// container in a sandboxed build (the folder comes from the system's
    /// file manager, not from `$HOME`). It is not made here: kui-persist
    /// makes it, with mode 0700, at the first store's open. KUI keeps its
    /// own stores in its `kui` subfolder.
    ///
    /// `None` when the system names no Application Support folder, when the
    /// id cannot be one folder's name (empty, `.`, `..`, or holding a `/` or
    /// a NUL), and off macOS for now: Linux's and Windows' folders come with
    /// their hosts (design 1.12 §7).
    #[must_use]
    pub fn data_dir(&self) -> Option<&Path> {
        self.data_dir.as_deref()
    }
}

/// The app's identity, read once per process.
///
/// The first call reads it, on any thread (`NSBundle`, `NSProcessInfo` and
/// `NSFileManager`'s shared manager need no hop to the main thread).
pub fn identity() -> &'static AppIdentity {
    static IDENTITY: OnceLock<AppIdentity> = OnceLock::new();
    IDENTITY.get_or_init(read)
}

/// The running binary's file name, or `app` when it cannot be read.
fn binary() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| Some(path.file_name()?.to_str()?.to_owned()))
        .unwrap_or_else(|| "app".to_owned())
}

/// The id: `bundle_id` unless it is missing or blank, else
/// `dev.kui.<binary>`.
fn id_of(bundle_id: Option<String>, binary: &str) -> String {
    bundle_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| format!("dev.kui.{binary}"))
}

/// `base` joined with `id`, when `id` is one plain folder name.
fn data_dir_in(base: Option<PathBuf>, id: &str) -> Option<PathBuf> {
    let plain = !id.trim().is_empty() && id != "." && id != ".." && !id.contains(['/', '\0']);
    if plain {
        base.map(|base| base.join(id))
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn read() -> AppIdentity {
    use objc2_foundation_03::{
        NSBundle, NSFileManager, NSProcessInfo, NSSearchPathDirectory, NSSearchPathDomainMask,
        NSString,
    };

    use crate::ns_string::utf8_of;

    let binary = binary();
    let bundle = NSBundle::mainBundle();
    let bundle_id = bundle.bundleIdentifier().and_then(|id| {
        let read = utf8_of(&id, str::to_owned);
        if read.is_none() && id.length() > 0 {
            // Once (the identity is read once): the id falls back and
            // differs from the bundle's. No value is logged.
            tracing::warn!("bundle identifier has no UTF-8 form; the app's id falls back");
        }
        read
    });
    let id = id_of(bundle_id, &binary);
    let name = ["CFBundleDisplayName", "CFBundleName"]
        .into_iter()
        .filter_map(|key| bundle.objectForInfoDictionaryKey(&NSString::from_str(key)))
        .filter_map(|value| value.downcast::<NSString>().ok())
        .filter_map(|name| utf8_of(&name, str::to_owned))
        .find(|name| !name.trim().is_empty())
        .unwrap_or_else(|| {
            utf8_of(&NSProcessInfo::processInfo().processName(), str::to_owned)
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| binary.clone())
        });
    let support = NSFileManager::defaultManager()
        .URLsForDirectory_inDomains(
            NSSearchPathDirectory::ApplicationSupportDirectory,
            NSSearchPathDomainMask::UserDomainMask,
        )
        .firstObject()
        .and_then(|url| url.to_file_path());
    let data_dir = data_dir_in(support, &id);
    if data_dir.is_none() {
        tracing::warn!(
            "the app has no data folder (no Application Support folder, or an id that is not \
             one folder name)"
        );
    }
    AppIdentity { id, name, data_dir }
}

#[cfg(not(target_os = "macos"))]
fn read() -> AppIdentity {
    let binary = binary();
    AppIdentity {
        id: id_of(None, &binary),
        name: binary,
        data_dir: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bundle's identifier is the id; a missing or blank one falls
    /// back to `dev.kui.<binary>`.
    #[test]
    fn the_id_is_the_bundle_s_or_dev_kui_and_the_binary() {
        assert_eq!(
            id_of(Some("com.example.notes".into()), "notes"),
            "com.example.notes"
        );
        for missing in [None, Some(String::new()), Some("  ".into())] {
            assert_eq!(id_of(missing, "notes"), "dev.kui.notes");
        }
    }

    /// The data folder is the base joined with the id, only when the id is
    /// one plain folder name: an id that would climb or nest gets none.
    #[test]
    fn the_data_folder_is_one_plain_folder_under_the_base() {
        let base = || Some(PathBuf::from("/base"));
        assert_eq!(
            data_dir_in(base(), "dev.kui.notes"),
            Some(PathBuf::from("/base/dev.kui.notes"))
        );
        for unsafe_id in ["", " ", ".", "..", "a/b", "../x", "/abs", "nul\0"] {
            assert_eq!(data_dir_in(base(), unsafe_id), None, "{unsafe_id:?}");
        }
        assert_eq!(data_dir_in(None, "dev.kui.notes"), None, "no base");
    }

    /// In this unbundled test binary: the id is `dev.kui.<binary>`, the
    /// name is not empty, and the data folder is the user's Application
    /// Support folder joined with the id. The same value on every call.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_unbundled_run_keeps_its_data_under_application_support() {
        let identity = identity();
        assert_eq!(identity.id(), format!("dev.kui.{}", binary()));
        assert!(!identity.name().trim().is_empty());
        let dir = identity.data_dir().expect("a data folder");
        assert_eq!(
            dir.file_name().and_then(|n| n.to_str()),
            Some(identity.id())
        );
        assert!(
            dir.parent()
                .is_some_and(|p| p.ends_with("Library/Application Support")),
            "{}",
            dir.display()
        );
        assert!(std::ptr::eq(identity, super::identity()), "read once");
    }

    /// A scratch identity: a test id, the binary's name, and a data folder
    /// of its own under the temporary folder, new at each call and not
    /// made; never the app's own.
    #[test]
    fn a_scratch_identity_keeps_its_data_under_the_temporary_folder() {
        let (one, two) = (AppIdentity::scratch(), AppIdentity::scratch());
        assert_eq!(one.id(), format!("dev.kui.test.{}", binary()));
        assert_eq!(one.name(), binary());
        let dir = one.data_dir().expect("a data folder");
        assert!(dir.starts_with(std::env::temp_dir()), "{}", dir.display());
        assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some(one.id()));
        assert!(!dir.exists(), "made: {}", dir.display());
        assert_ne!(one.data_dir(), two.data_dir());
        assert_ne!(one.data_dir(), identity().data_dir());
    }
}
