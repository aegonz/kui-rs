//! The Keychain's fake (host-seam note §4 (f)): items in memory, for
//! headless tests. The fake host's running mode answers Keychain requests
//! from one (`FakeHost::keychain`); a test that holds its requests answers
//! them with [`MemoryKeychain::answer`].

use std::collections::BTreeMap;

use kui_types::host::{HostError, HostJob, HostReply, HostRequest, KeychainOp, Secret};
use parking_lot::Mutex;

/// Keychain items in memory, by service and account.
///
/// It answers as the system's Keychain does: a store replaces an item's
/// secret or adds the item, a read of no item answers `None`, a delete
/// answers whether there was one. Each read hands out a copy; the copies
/// it keeps are zeroed as they drop (`Secret`).
#[derive(Default)]
pub struct MemoryKeychain {
    items: Mutex<BTreeMap<(String, String), Secret>>,
}

impl std::fmt::Debug for MemoryKeychain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryKeychain")
            .field("items", &self.items.lock().len())
            .finish()
    }
}

impl MemoryKeychain {
    /// The service a request leaves out, in the fake: the app's own.
    pub const APP_SERVICE: &str = "dev.kui.test";

    /// A keychain with no item.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Run `op` after its request's check, as the worker would.
    ///
    /// # Errors
    ///
    /// The check's `Invalid`.
    pub fn run(&self, op: &KeychainOp) -> Result<HostReply, HostError> {
        op.check()?;
        let item = op.item();
        let key = (
            item.service
                .as_deref()
                .unwrap_or(Self::APP_SERVICE)
                .to_owned(),
            item.account.clone(),
        );
        let mut items = self.items.lock();
        Ok(match op {
            KeychainOp::Store(store) => {
                items.insert(key, Secret::from(store.secret.expose()));
                HostReply::Done
            }
            KeychainOp::Read(_) => {
                HostReply::Secret(items.get(&key).map(|secret| Secret::from(secret.expose())))
            }
            KeychainOp::Delete(_) => HostReply::Deleted(items.remove(&key).is_some()),
        })
    }

    /// Answer a held job: a Keychain request from these items; any other
    /// request `Unsupported`. A cancel answers nothing (it carries no sink).
    pub fn answer(&self, job: HostJob) {
        let result = match &job.request {
            HostRequest::Keychain(op) => self.run(op),
            _ => Err(HostError::Unsupported),
        };
        job.answer(result);
    }

    /// Whether `service` (the app's own when `None`) holds item `account`.
    #[must_use]
    pub fn contains(&self, service: Option<&str>, account: &str) -> bool {
        self.items.lock().contains_key(&(
            service.unwrap_or(Self::APP_SERVICE).to_owned(),
            account.to_owned(),
        ))
    }

    /// How many items it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.lock().len()
    }

    /// Whether it holds no item.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.lock().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use kui_types::host::{DeleteSecret, ReadSecret, ReplySink, StoreSecret};

    use super::*;

    type Log = Arc<StdMutex<Vec<Result<HostReply, HostError>>>>;

    struct Record(Log);

    impl ReplySink for Record {
        fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
            self.0.lock().unwrap().push(result);
        }
    }

    fn job(log: &Log, request: impl Into<HostRequest>) -> HostJob {
        HostJob::new(request.into(), Some(Box::new(Record(Arc::clone(log)))))
    }

    /// Store, read, delete, then a read answers `None` and a delete
    /// `false`; a store over an item replaces its secret; services keep
    /// their items apart.
    #[test]
    fn a_store_read_delete_cycle() {
        let keychain = MemoryKeychain::new();
        let log = Log::default();
        for request in [
            HostRequest::from(StoreSecret::new("user", "first")),
            StoreSecret::new("user", "second").into(),
            StoreSecret::new("user", "elsewhere")
                .in_service("org.a.example")
                .into(),
            ReadSecret::new("user").into(),
            DeleteSecret::new("user").into(),
            ReadSecret::new("user").into(),
            DeleteSecret::new("user").into(),
        ] {
            keychain.answer(job(&log, request));
        }
        assert_eq!(
            *log.lock().unwrap(),
            [
                Ok(HostReply::Done),
                Ok(HostReply::Done),
                Ok(HostReply::Done),
                Ok(HostReply::Secret(Some(Secret::from("second")))),
                Ok(HostReply::Deleted(true)),
                Ok(HostReply::Secret(None)),
                Ok(HostReply::Deleted(false)),
            ]
        );
        assert!(keychain.contains(Some("org.a.example"), "user"));
        assert!(!keychain.contains(None, "user"));
        assert_eq!(keychain.len(), 1);
    }

    /// The request's check runs first (an empty secret is refused, as the
    /// system host refuses it, F-749); a request of another service is not
    /// the keychain's.
    #[test]
    fn it_checks_first_and_answers_only_the_keychain() {
        let keychain = MemoryKeychain::new();
        let log = Log::default();
        keychain.answer(job(&log, ReadSecret::new("")));
        keychain.answer(job(&log, StoreSecret::new("user", "")));
        keychain.answer(job(&log, kui_types::host::Activate));
        assert_eq!(
            *log.lock().unwrap(),
            [
                Err(HostError::Invalid("the Keychain account is empty")),
                Err(HostError::Invalid("the Keychain secret is empty")),
                Err(HostError::Unsupported),
            ]
        );
        assert!(keychain.is_empty());
    }
}
