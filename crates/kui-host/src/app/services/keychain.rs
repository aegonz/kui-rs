//! The Keychain (host-seam note §4 (f)): generic-password items in the
//! user's file-based keychains, through Security's item calls. Worker
//! jobs, after the request's own check.
//!
//! - **Calls.** `SecItemCopyMatching`, `SecItemAdd`, `SecItemUpdate` and
//!   `SecItemDelete`, declared here with Security linked by hand (the
//!   reviewed framework list, `tests/frameworks.rs`), on query dictionaries
//!   built with Core Foundation. A store updates the item's secret, then
//!   adds the item when there was none (and updates once more if another
//!   process added it in between). A new item carries the app's name as
//!   its label. The file-based keychains never sync.
//! - **Which keychain.** An add goes to the default keychain (the login
//!   keychain unless the user changed it); lookups (a read, an update, a
//!   delete) follow the search list, so an item of the same service and
//!   account in another keychain of the list is the one read or updated.
//!   The file-based keychains work with an ad hoc signature. The
//!   data-protection keychain needs a team-signed build (a later option,
//!   with a migration the API hides).
//! - **The worker only.** A call can wait on a system prompt for as long as
//!   the user leaves it, so it never runs on the main thread or a UI
//!   thread. No call here hops to the main thread: the exit hook's
//!   `ExitCx::wait` parks it, and a call that waited on it would wait out
//!   the hook's bound (the `ignored` test `no_call_needs_the_main_thread`
//!   reads it with the main thread parked).
//! - **Errors.** Not found answers `None` (a read) or `false` (a delete);
//!   interaction not allowed answers `NotAllowed`; an authorization failure
//!   or the user's cancel answers `Denied`; any other status `Os`.
//! - **Secrets.** A read copies the item's bytes into a [`Secret`], which
//!   zeroes them as it drops. The OS's own buffers (the store's `CFData`,
//!   the read's result) are freed by the OS unzeroed: a known limit.
//!
//! The service a request leaves out is the app's own: its bundle id, or
//! `dev.kui.<binary name>` in a run with no bundle.

use std::path::Path;
use std::ptr::NonNull;
use std::sync::OnceLock;

use kui_types::host::{HostError, HostJob, HostReply, HostRequest, KeychainOp, Secret};
use objc2_core_foundation_03::{CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_foundation_03::{NSBundle, NSProcessInfo, NSString};

use crate::ns_string::utf8_of;

/// Security's status codes (`SecBase.h`).
type OsStatus = i32;
/// `errSecSuccess`.
const SUCCESS: OsStatus = 0;
/// `errSecUserCanceled`: the user cancelled the prompt.
const USER_CANCELED: OsStatus = -128;
/// `errSecAuthFailed`: the user or the item's access list refused.
const AUTH_FAILED: OsStatus = -25_293;
/// `errSecDuplicateItem`: an add found the item there.
const DUPLICATE_ITEM: OsStatus = -25_299;
/// `errSecItemNotFound`.
const ITEM_NOT_FOUND: OsStatus = -25_300;
/// `errSecInteractionNotAllowed`: the call needs a prompt the system will
/// not show (no user session, a locked keychain with no UI).
const INTERACTION_NOT_ALLOWED: OsStatus = -25_308;

// Security's item calls and the keys they take (`SecItem.h`). The keys are
// `CFStringRef` constants, set once the framework is linked.
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: &'static CFString;
    static kSecClassGenericPassword: &'static CFString;
    static kSecAttrService: &'static CFString;
    static kSecAttrAccount: &'static CFString;
    static kSecAttrLabel: &'static CFString;
    static kSecValueData: &'static CFString;
    static kSecReturnData: &'static CFString;
    static kSecMatchLimit: &'static CFString;
    static kSecMatchLimitOne: &'static CFString;
    fn SecItemAdd(attributes: &CFDictionary, result: *mut *const CFType) -> OsStatus;
    fn SecItemCopyMatching(query: &CFDictionary, result: *mut *const CFType) -> OsStatus;
    fn SecItemUpdate(query: &CFDictionary, attributes_to_update: &CFDictionary) -> OsStatus;
    fn SecItemDelete(query: &CFDictionary) -> OsStatus;
}

/// Run one checked worker job: a Keychain store, read or delete.
pub(super) fn run(job: HostJob) {
    let result = match &job.request {
        HostRequest::Keychain(op) => perform(op, app()),
        _ => Err(HostError::Unsupported),
    };
    super::answer(job, result);
}

/// The app's own names: the service a request leaves out, and the label a
/// new item carries.
struct AppNames {
    service: String,
    label: String,
}

/// The app's names, read once: the bundle's id and name, or, with no
/// bundle, `dev.kui.<binary name>` and the process's name, else the
/// binary's. Each is read checked ([`utf8_of`], F-767): a name with no UTF-8
/// form is passed over, as an empty one is, so the label is never empty.
///
/// F-717: the app's identity (1.12's `identity()`, host-seam note §5) must
/// name the same service; once it lands, this reads it instead of keeping
/// a second copy that could drift.
fn app() -> &'static AppNames {
    static APP: OnceLock<AppNames> = OnceLock::new();
    APP.get_or_init(|| {
        // `NSBundle` and `NSProcessInfo` are thread-safe: no hop to the
        // main thread.
        let bundle = NSBundle::mainBundle();
        let binary = std::env::current_exe()
            .ok()
            .and_then(|path| file_name(&path))
            .unwrap_or_else(|| "app".to_owned());
        let service = bundle
            .bundleIdentifier()
            .and_then(|id| {
                let read = utf8_of(&id, str::to_owned);
                if read.is_none() && id.length() > 0 {
                    // Once (the names are read once): the service falls back
                    // and differs from the bundle's. No value is logged.
                    tracing::warn!(
                        "bundle identifier has no UTF-8 form; Keychain service falls back"
                    );
                }
                read
            })
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("dev.kui.{binary}"));
        let label = ["CFBundleDisplayName", "CFBundleName"]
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
        AppNames { service, label }
    })
}

/// A path's last part, as text.
fn file_name(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_owned)
}

/// `op` on the item it names, in `app`'s service when it names none.
fn perform(op: &KeychainOp, app: &AppNames) -> Result<HostReply, HostError> {
    let item = op.item();
    let service = CFString::from_str(item.service.as_deref().unwrap_or(&app.service));
    let account = CFString::from_str(&item.account);
    let names = Names {
        service: &service,
        account: &account,
    };
    match op {
        KeychainOp::Store(store) => {
            store_item(names, store.secret.expose(), &app.label).map(|()| HostReply::Done)
        }
        KeychainOp::Read(_) => read_item(names).map(HostReply::Secret),
        KeychainOp::Delete(_) => delete_item(names).map(HostReply::Deleted),
    }
}

/// An item's service and account, as Core Foundation strings.
#[derive(Clone, Copy)]
struct Names<'a> {
    service: &'a CFString,
    account: &'a CFString,
}

/// The dictionaries Security's item calls take.
type Query = CFRetained<CFDictionary<CFString, CFType>>;

/// A query dictionary: the item's class, service and account, then `more`.
fn query(names: Names<'_>, more: &[(&CFString, &CFType)]) -> Query {
    // SAFETY: Security's constants, set once the framework is linked.
    let (class, generic, service, account) = unsafe {
        (
            kSecClass,
            kSecClassGenericPassword,
            kSecAttrService,
            kSecAttrAccount,
        )
    };
    let mut keys: Vec<&CFString> = vec![class, service, account];
    let mut values: Vec<&CFType> = vec![&**generic, &**names.service, &**names.account];
    for &(key, value) in more {
        keys.push(key);
        values.push(value);
    }
    CFDictionary::from_slices(&keys, &values)
}

/// Store `secret`: update the item's data, or add the item when there is
/// none; an add that finds the item (another process added it meanwhile)
/// updates once more.
fn store_item(names: Names<'_>, secret: &[u8], label: &str) -> Result<(), HostError> {
    let data = CFData::from_bytes(secret);
    let lookup = query(names, &[]);
    // SAFETY: Security's constant.
    let value_key = unsafe { kSecValueData };
    let update: Query = CFDictionary::from_slices(&[value_key], &[&**data]);
    // SAFETY: two valid dictionaries.
    let updated = unsafe { SecItemUpdate(lookup.as_opaque(), update.as_opaque()) };
    if updated != ITEM_NOT_FOUND {
        return status(updated);
    }
    let label = CFString::from_str(label);
    // SAFETY: Security's constant.
    let label_key = unsafe { kSecAttrLabel };
    let attributes = query(names, &[(value_key, &**data), (label_key, &**label)]);
    // SAFETY: a valid dictionary; no result asked for.
    let added = unsafe { SecItemAdd(attributes.as_opaque(), std::ptr::null_mut()) };
    if added == DUPLICATE_ITEM {
        // SAFETY: two valid dictionaries.
        return status(unsafe { SecItemUpdate(lookup.as_opaque(), update.as_opaque()) });
    }
    status(added)
}

/// The item's secret; `None` when there is no such item.
fn read_item(names: Names<'_>) -> Result<Option<Secret>, HostError> {
    // SAFETY: Security's constants.
    let (return_data, limit, one) = unsafe { (kSecReturnData, kSecMatchLimit, kSecMatchLimitOne) };
    let lookup = query(
        names,
        &[(return_data, &**CFBoolean::new(true)), (limit, &**one)],
    );
    let mut result: *const CFType = std::ptr::null();
    // SAFETY: a valid query; `result` receives a +1 reference or stays
    // null.
    let read = unsafe { SecItemCopyMatching(lookup.as_opaque(), &raw mut result) };
    // SAFETY: a +1 reference (or null), now owned: it is released even on
    // an error.
    let result =
        NonNull::new(result.cast_mut()).map(|found| unsafe { CFRetained::from_raw(found) });
    match read {
        ITEM_NOT_FOUND => Ok(None),
        SUCCESS => {
            // A success with no data cannot come with `kSecReturnData`
            // alone; it answers the success's own status, not `Lost`
            // (which says the work never answered).
            let data = result
                .and_then(|found| found.downcast::<CFData>().ok())
                .ok_or(HostError::Os(i64::from(SUCCESS)))?;
            // SAFETY: `data` is not changed while its bytes are copied.
            Ok(Some(Secret::from(unsafe { data.as_bytes_unchecked() })))
        }
        other => Err(error(other)),
    }
}

/// Delete the item; whether there was one.
fn delete_item(names: Names<'_>) -> Result<bool, HostError> {
    // SAFETY: a valid query.
    match unsafe { SecItemDelete(query(names, &[]).as_opaque()) } {
        SUCCESS => Ok(true),
        ITEM_NOT_FOUND => Ok(false),
        other => Err(error(other)),
    }
}

/// `Ok` on success, else the status's error.
fn status(status: OsStatus) -> Result<(), HostError> {
    if status == SUCCESS {
        Ok(())
    } else {
        Err(error(status))
    }
}

/// The host error for a failed call's status.
fn error(status: OsStatus) -> HostError {
    match status {
        INTERACTION_NOT_ALLOWED => HostError::NotAllowed,
        AUTH_FAILED | USER_CANCELED => HostError::Denied,
        other => HostError::Os(i64::from(other)),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use kui_types::host::{DeleteSecret, ReadSecret, StoreSecret};

    use super::*;

    /// A service no other run uses, so an item a crashed run left is never
    /// read by another build (which macOS would prompt for).
    fn unique_service() -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        format!("org.kui.test.keychain.{}-{nanos}", std::process::id())
    }

    fn names() -> AppNames {
        AppNames {
            service: unique_service(),
            label: "KUI keychain test".to_owned(),
        }
    }

    /// Statuses map to the seam's errors.
    #[test]
    fn statuses_map_to_host_errors() {
        assert_eq!(status(SUCCESS), Ok(()));
        assert_eq!(error(INTERACTION_NOT_ALLOWED), HostError::NotAllowed);
        assert_eq!(error(AUTH_FAILED), HostError::Denied);
        assert_eq!(error(USER_CANCELED), HostError::Denied);
        assert_eq!(error(-25_291), HostError::Os(-25_291));
    }

    /// The app's service with no bundle: `dev.kui.<binary name>`; its label
    /// is never empty.
    #[test]
    fn an_unbundled_test_names_its_service_after_its_binary() {
        let app = app();
        assert!(app.service.starts_with("dev.kui."), "{}", app.service);
        assert!(!app.label.trim().is_empty());
    }

    /// In the real login keychain, under a service of its own: a store, a
    /// read of it, a second store that replaces it, a delete, then a read
    /// and a delete that find nothing. Run by hand
    /// (`cargo test -p kui-host --lib keychain -- --ignored`): it writes to
    /// the login keychain of whoever runs it.
    #[test]
    #[ignore = "writes to the login keychain: run by hand with --ignored"]
    fn a_store_read_delete_cycle_in_the_login_keychain() {
        let app = names();
        let read = || perform(&KeychainOp::Read(ReadSecret::new("cycle")), &app);
        let delete = || perform(&KeychainOp::Delete(DeleteSecret::new("cycle")), &app);
        // Leave nothing behind, whatever fails.
        struct Cleanup<'a>(&'a AppNames);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = perform(&KeychainOp::Delete(DeleteSecret::new("cycle")), self.0);
            }
        }
        let _cleanup = Cleanup(&app);
        assert_eq!(read(), Ok(HostReply::Secret(None)), "nothing yet");
        for secret in ["first secret", "second, longer secret"] {
            let store = StoreSecret::new("cycle", secret);
            assert_eq!(
                perform(&KeychainOp::Store(store), &app),
                Ok(HostReply::Done)
            );
            assert_eq!(
                read(),
                Ok(HostReply::Secret(Some(Secret::from(secret)))),
                "the stored secret reads back"
            );
        }
        assert_eq!(delete(), Ok(HostReply::Deleted(true)));
        assert_eq!(read(), Ok(HostReply::Secret(None)), "gone");
        assert_eq!(delete(), Ok(HostReply::Deleted(false)), "nothing to delete");
    }

    /// A Keychain call needs no main thread: run on another thread while
    /// this one is parked in a channel wait (and the process's main thread,
    /// libtest's, serves no main queue), a read and a delete of an item
    /// that is not there both answer. A call that hopped to the main
    /// thread would never return. Run by hand with the cycle above.
    #[test]
    #[ignore = "reads the login keychain: run by hand with --ignored"]
    fn no_call_needs_the_main_thread() {
        let (done, answers) = mpsc::channel();
        std::thread::spawn(move || {
            let app = names();
            let read = perform(&KeychainOp::Read(ReadSecret::new("absent")), &app);
            let delete = perform(&KeychainOp::Delete(DeleteSecret::new("absent")), &app);
            let _ = done.send((read, delete));
        });
        assert_eq!(
            answers.recv_timeout(Duration::from_secs(10)),
            Ok((Ok(HostReply::Secret(None)), Ok(HostReply::Deleted(false))))
        );
    }
}
