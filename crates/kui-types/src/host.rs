//! The host seam's plain data (host-seam note §3.2, B1a, B1b).
//!
//! What app code asks the OS for ([`HostRequest`]), its answer
//! ([`HostReply`] or [`HostError`]), and the job that carries a request
//! from the window that asked to the thread that runs it ([`HostJob`]).
//! App code names a request by its own type ([`OpenUrl`], [`Reveal`],
//! [`Activate`], the window's [`DragWindow`] and [`TitleBarAction`], the
//! panels' [`OpenPanel`] and [`SavePanel`], the Keychain's
//! [`StoreSecret`], [`ReadSecret`] and [`DeleteSecret`]), each
//! an [`Ask`] that names its answer's type; a
//! cancel is the seam's own and no `Ask`, so app code never starts one.
//! kui-core builds requests (`kui_core::host::HostCall`,
//! `Lease::host_send`) and kui-host runs them. Each can name this crate and
//! neither can name the other (kui-core's `tests/dependency_gate.rs`), so
//! the data lives here. It is std only.
//!
//! - **A request is plain data,** so a test's fake host can match on it.
//!   The enums are `#[non_exhaustive]`: each service adds its request and
//!   its reply in its own PR, with its executor and its fake.
//! - **Each request runs on one executor** ([`Executor`]): the main thread
//!   (AppKit) or the host worker (calls that may block).
//! - **A job answers once.** [`HostJob::answer`] gives its reply sink the
//!   result. A job dropped unanswered answers [`HostError::Lost`] as it
//!   drops (a panic in its work, the run ending with it queued), so no
//!   requester waits for ever. A cancelled job's sink is dropped unanswered
//!   instead ([`HostJob::forget`]): its requester no longer waits, and an
//!   answer would only wake its window for nothing.
//! - **A cancelled job still queued never runs.** Every queue on a job's way
//!   (the window's outbox, its host-call cell, the worker's queue) takes a
//!   cancel in through [`HostJob::queue_into`]: a cancel whose request still
//!   waits there removes it, unanswered, and goes no further. Only a cancel
//!   for work that has left every queue reaches its executor.

use std::collections::VecDeque;
use std::fmt;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// A request's process-wide number. A [`HostRequest::Cancel`] names the
/// request it ends by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Ticket(NonZeroU64);

impl Ticket {
    /// The next ticket: one relaxed increment of a process-wide counter.
    #[must_use]
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(NonZeroU64::new(n).expect("fewer than 2^64 tickets"))
    }

    /// Its number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

/// Where a request runs. Each request kind has one
/// ([`HostRequest::executor`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Executor {
    /// The main thread, from the process executor's own run-loop source:
    /// AppKit calls (panels, open URL, reveal, activate).
    Main,
    /// The host worker: calls that may block and are safe off the main
    /// thread (the Keychain).
    Worker,
}

/// Open a URL with the app the system picks for it (host-seam note §4 (c)).
///
/// [`Self::web`] takes an http or https link with a host (a sign-in page,
/// a consent page); [`Self::any`] any URL with a scheme. Its `Debug` prints
/// the scheme (when the URL has a valid one) and the length only: a link
/// can carry a token, and a malformed one can start with it.
#[derive(Clone, PartialEq, Eq)]
pub struct OpenUrl {
    /// The URL, as given.
    pub url: String,
    /// Only an http or https URL with a host may open.
    pub only_web: bool,
}

impl OpenUrl {
    /// An http or https link with a host, opened in the default browser.
    #[must_use]
    pub fn web(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            only_web: true,
        }
    }

    /// Any URL with a scheme, opened by the app that handles it: `file:`
    /// and script schemes included. Never give it untrusted input (a URL
    /// from the network, a document or an app event): use [`Self::web`]
    /// for links.
    #[must_use]
    pub fn any(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            only_web: false,
        }
    }

    /// Whether the URL may be opened, so the fake host and the system host
    /// agree: every executor checks this first and answers its error.
    ///
    /// The URL must have a scheme (a letter, then letters, digits, `+`,
    /// `-` or `.`, then `:`), and every character must be one RFC 3986
    /// allows unencoded, or a `%` escape: the system host parses with
    /// encoding off, so a string it would have to percent-encode is not a
    /// URL. Under [`Self::only_web`] the scheme must be http or https (any
    /// case), followed by `//` and a host that is not empty.
    ///
    /// # Errors
    ///
    /// [`HostError::Invalid`], naming the rule the URL breaks.
    pub fn check(&self) -> Result<(), HostError> {
        let url = self.url.as_str();
        let Some((scheme, rest)) = split_scheme(url) else {
            return Err(HostError::Invalid("the URL has no scheme"));
        };
        if !url_chars_ok(url.as_bytes()) {
            return Err(HostError::Invalid(
                "the URL has a character it must percent-encode",
            ));
        }
        if self.only_web {
            if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
                return Err(HostError::Invalid("only an http or https URL opens here"));
            }
            if host_of(rest).is_none_or(str::is_empty) {
                return Err(HostError::Invalid("the URL has no host"));
            }
        }
        Ok(())
    }
}

impl fmt::Debug for OpenUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Only a valid scheme: what precedes the first colon of a
        // malformed URL may be a user name or a token.
        let scheme = split_scheme(&self.url).map_or("", |(scheme, _)| scheme);
        f.debug_struct("OpenUrl")
            .field("scheme", &scheme)
            .field("len", &self.url.len())
            .field("only_web", &self.only_web)
            .finish()
    }
}

/// `url`'s scheme and the rest past its `:`, when it starts with a valid
/// scheme: a letter, then letters, digits, `+`, `-` or `.`.
fn split_scheme(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once(':')?;
    let mut chars = scheme.bytes();
    let valid = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'));
    valid.then_some((scheme, rest))
}

/// Whether every byte of `url` is one RFC 3986 allows unencoded
/// (unreserved, a general or a sub-delimiter), or starts a `%` escape of
/// two hex digits.
fn url_chars_ok(url: &[u8]) -> bool {
    let mut at = 0;
    while let Some(&c) = url.get(at) {
        if c == b'%' {
            let hex = |i: usize| url.get(i).is_some_and(u8::is_ascii_hexdigit);
            if !(hex(at + 1) && hex(at + 2)) {
                return false;
            }
            at += 3;
            continue;
        }
        let allowed = c.is_ascii_alphanumeric()
            || matches!(
                c,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b':'
                    | b'/'
                    | b'?'
                    | b'#'
                    | b'['
                    | b']'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
            );
        if !allowed {
            return false;
        }
        at += 1;
    }
    true
}

/// The host of `rest`, the URL past its scheme's `:`, when it starts with
/// `//`: the authority up to its path, query or fragment, past any user
/// information, before any port. A bracketed (IPv6) host keeps its
/// brackets' contents.
fn host_of(rest: &str) -> Option<&str> {
    let authority = rest.strip_prefix("//")?;
    let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    let authority = &authority[..end];
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if let Some(bracketed) = host.strip_prefix('[') {
        return Some(bracketed.split_once(']').map_or("", |(inner, _)| inner));
    }
    Some(host.split_once(':').map_or(host, |(name, _)| name))
}

/// Show files in the Finder, selected, after an export (host-seam note
/// §4 (c)). Answers `()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reveal {
    /// The files to select.
    pub paths: Vec<PathBuf>,
}

impl Reveal {
    /// Select `paths` in the Finder.
    #[must_use]
    pub fn new(paths: impl IntoIterator<Item = impl Into<PathBuf>>) -> Self {
        Self {
            paths: paths.into_iter().map(Into::into).collect(),
        }
    }

    /// Whether it may be shown: at least one file, each path absolute and
    /// UTF-8. The Finder takes them as strings, so a lossy one could select
    /// another file, and a relative one would resolve against the process's
    /// working directory, not the app's idea of where it is. Every
    /// executor, the fake host's included, checks it first.
    ///
    /// # Errors
    ///
    /// `Invalid`, saying which rule failed.
    pub fn check(&self) -> Result<(), HostError> {
        if self.paths.is_empty() {
            return Err(HostError::Invalid("no file to reveal"));
        }
        if self.paths.iter().any(|path| path.to_str().is_none()) {
            return Err(HostError::Invalid("a path is not UTF-8"));
        }
        if self.paths.iter().any(|path| !path.is_absolute()) {
            return Err(HostError::Invalid("a path is not absolute"));
        }
        Ok(())
    }
}

/// Ask to bring the app forward, after a browser round trip (host-seam
/// note §4 (c)). The OS may decline (activation is cooperative since
/// macOS 14). Answers `()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activate;

/// Move the asking window with the pointer, from its own drag area.
/// Answers `()`.
///
/// The press in progress becomes the system's window drag, which moves the
/// window until the button comes up. For a primary-button drag that began
/// on the window's own drag area (an empty toolbar row), sent once the drag
/// starts.
///
/// The host does nothing when the button is already up as the request
/// runs: a quick flick can end first, and a drag started then would stick
/// to the pointer. Nor does it in full screen, or when the window cannot
/// move. Once the system has the press, the window hears the pointer taken
/// (`Input::Cancel` in kui-core): the press ends there, a late button-up
/// does nothing, and the next press is a first click. From a window only:
/// a request with no window answers `NoWindow`.
///
/// The request does not name its press: the host hands over the window's
/// newest primary press. A release and a new press (on a button, say) that
/// both reach the host before the request would move the window from the
/// new press, which takes the app a frame or more behind the pointer,
/// mid-gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DragWindow;

/// Do the user's title-bar double-click action on the asking window.
/// Answers `()`.
///
/// The action is System Settings' "Double-click a window's title bar to":
/// zoom, minimise, or nothing. A value the host does not know zooms. A
/// window that cannot be resized does not zoom, one that cannot be
/// minimised does not minimise, and a full-screen window does neither. For
/// a double-click on the window's own drag area. From a window only, as
/// [`DragWindow`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TitleBarAction;

/// Pick files or folders to open (host-seam note §4 (e)).
///
/// An open panel, as a sheet on the asking window, or free-standing when
/// asked from a handle (no window). Answers the paths picked,
/// `Vec<PathBuf>`, empty when the user cancels.
///
/// One sheet shows on a window at a time: a second request while one shows
/// answers [`HostError::Busy`] (a view starts it with `try_start`).
///
/// A free-standing panel does not bring the app forward: asked while the
/// user is in another app, it may show behind that app, with no Dock
/// bounce, and its answer waits until the user comes back. An app that
/// wants it in front sends [`Activate`] first, which the OS may decline;
/// KUI never takes focus from another app on its own.
///
/// The window's close, or the run's end, answers a panel still showing
/// [`HostError::Lost`], never "nothing picked"; a window already hidden
/// for its close answers [`HostError::NoWindow`]. A sheet that something
/// other than the close ends (its window closed by other code) answers as
/// AppKit ends it: as the user's Cancel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPanel {
    /// The text at the panel's top; the system's own when `None`.
    pub title: Option<String>,
    /// The default button's label; the system's ("Open") when `None`.
    pub prompt: Option<String>,
    /// The folder it shows first, absolute; the one the user last saw
    /// when `None`.
    pub directory: Option<PathBuf>,
    /// The types it enables: type identifiers (`public.png`) or filename
    /// extensions (`csv`, one part: `gz`, not `tar.gz`, which names no
    /// type); every file when empty. An identifier must be one the system
    /// or the app's Info.plist declares: the system host answers
    /// [`HostError::Invalid`] for a compound extension or an undeclared
    /// identifier, so an app's own format is best given as its one-part
    /// extension. The check here ([`OpenPanel::check`]) and the fake host
    /// accept both; a test makes the fake refuse one with
    /// `ScriptedPanels::refuse_type` (kui-host).
    pub types: Vec<String>,
    /// Whether more than one may be picked.
    pub multiple: bool,
    /// Whether folders may be picked.
    pub folders: bool,
    /// Whether files may be picked.
    pub files: bool,
}

impl OpenPanel {
    /// Pick one file.
    #[must_use]
    pub const fn files() -> Self {
        Self {
            title: None,
            prompt: None,
            directory: None,
            types: Vec::new(),
            multiple: false,
            folders: false,
            files: true,
        }
    }

    /// Pick one folder.
    #[must_use]
    pub const fn folders() -> Self {
        Self {
            title: None,
            prompt: None,
            directory: None,
            types: Vec::new(),
            multiple: false,
            folders: true,
            files: false,
        }
    }

    /// Let more than one be picked.
    #[must_use]
    pub const fn multiple(mut self) -> Self {
        self.multiple = true;
        self
    }

    /// Enable only `types`: type identifiers or filename extensions, as
    /// [`Self::types`] says (one part; a declared identifier).
    #[must_use]
    pub fn of_types(mut self, types: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.types = types.into_iter().map(Into::into).collect();
        self
    }

    /// Show `directory` first.
    #[must_use]
    pub fn in_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.directory = Some(directory.into());
        self
    }

    /// Show `title` at the panel's top.
    #[must_use]
    pub fn titled(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Label the default button `prompt`.
    #[must_use]
    pub fn prompt(mut self, prompt: impl Into<String>) -> Self {
        self.prompt = Some(prompt.into());
        self
    }

    /// Whether it may be shown: it picks files or folders, its directory
    /// is absolute and UTF-8, and no type is empty. Every executor, the
    /// fake host's included, checks it first.
    ///
    /// # Errors
    ///
    /// `Invalid`, saying which rule failed.
    pub fn check(&self) -> Result<(), HostError> {
        if !self.files && !self.folders {
            return Err(HostError::Invalid(
                "the panel picks neither files nor folders",
            ));
        }
        check_panel(self.directory.as_deref(), &self.types)
    }
}

/// Pick where to save a file (host-seam note §4 (e)).
///
/// A save panel, as a sheet on the asking window, or free-standing when
/// asked from a handle. Answers the path picked, `Option<PathBuf>`, `None`
/// when the user cancels. A file may already be there if the user chose to
/// replace it.
///
/// One sheet shows on a window at a time, and a free-standing one does not
/// bring the app forward (send [`Activate`] first), as for [`OpenPanel`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavePanel {
    /// The name the name field starts with; empty when `None`.
    pub name: Option<String>,
    /// The folder it shows first, absolute; the one the user last saw
    /// when `None`.
    pub directory: Option<PathBuf>,
    /// The types it may save as: type identifiers or filename extensions
    /// (one part: `gz`, not `tar.gz`); any when empty. The first one's
    /// extension is added to a name typed without one. As for
    /// [`OpenPanel::types`], the system host answers [`HostError::Invalid`]
    /// for a compound extension or an identifier neither the system nor
    /// the app's Info.plist declares, where the check and the fake host
    /// accept it: give an app's own format as its one-part extension
    /// (`SavePanel::new().of_types(["layout"])`, not `com.example.layout`
    /// from a binary with no Info.plist).
    pub types: Vec<String>,
    /// Whether the panel offers to make a new folder.
    pub create_folders: bool,
}

impl SavePanel {
    /// Pick where to save, with a New Folder button.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            name: None,
            directory: None,
            types: Vec::new(),
            create_folders: true,
        }
    }

    /// Start the name field with `name`.
    #[must_use]
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Save only as `types`: type identifiers or filename extensions, as
    /// [`Self::types`] says (one part; a declared identifier).
    #[must_use]
    pub fn of_types(mut self, types: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.types = types.into_iter().map(Into::into).collect();
        self
    }

    /// Show `directory` first.
    #[must_use]
    pub fn in_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.directory = Some(directory.into());
        self
    }

    /// Offer no New Folder button.
    #[must_use]
    pub const fn no_new_folder(mut self) -> Self {
        self.create_folders = false;
        self
    }

    /// Whether it may be shown: its name holds no `/`, its directory is
    /// absolute and UTF-8, and no type is empty. Every executor checks it
    /// first.
    ///
    /// # Errors
    ///
    /// `Invalid`, saying which rule failed.
    pub fn check(&self) -> Result<(), HostError> {
        if self.name.as_deref().is_some_and(|name| name.contains('/')) {
            return Err(HostError::Invalid("the name holds a '/'"));
        }
        check_panel(self.directory.as_deref(), &self.types)
    }
}

impl Default for SavePanel {
    fn default() -> Self {
        Self::new()
    }
}

/// The rules both panels share: an absolute UTF-8 directory, no empty type.
fn check_panel(directory: Option<&std::path::Path>, types: &[String]) -> Result<(), HostError> {
    if let Some(directory) = directory {
        if directory.to_str().is_none() {
            return Err(HostError::Invalid("the directory is not UTF-8"));
        }
        if !directory.is_absolute() {
            return Err(HostError::Invalid("the directory is not absolute"));
        }
    }
    if types
        .iter()
        .any(|kind| kind.trim().trim_start_matches('.').is_empty())
    {
        return Err(HostError::Invalid("a type is empty"));
    }
    Ok(())
}

/// A secret's bytes: a password, a token (host-seam note §4 (f)). What the
/// Keychain stores ([`StoreSecret`]) and reads back ([`ReadSecret`]).
///
/// - **It zeroes its bytes as it drops,** with volatile writes the compiler
///   keeps.
/// - **Its `Debug` prints neither its bytes nor its length.**
/// - **Two secrets compare with no early exit** for a given length: the
///   compare reads every byte, whatever differs first, behind
///   `std::hint::black_box`, a best-effort barrier to the optimiser, not
///   a constant-time guarantee the compiler makes.
/// - **It has no `Clone`:** each copy is one more buffer to zero.
///   [`Self::expose`] lends the bytes.
///
/// What it cannot zero: a copy made before it took the bytes (a `String`
/// the app built, a network buffer), and the OS's copies (the Keychain's
/// own buffers, freed by the OS unzeroed).
pub struct Secret {
    bytes: Box<[u8]>,
}

impl Secret {
    /// A secret holding `bytes`. A `Vec` or a `String` moves in; a `&[u8]`
    /// or a `&str` is copied (the caller's copy stays the caller's). A
    /// moved buffer with spare capacity is copied to an exact one, and the
    /// old buffer, spare capacity included, is zeroed before it is freed.
    #[must_use]
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        let mut bytes = bytes.into();
        if bytes.len() == bytes.capacity() {
            // No reallocation: the box takes this very buffer.
            return Self {
                bytes: bytes.into_boxed_slice(),
            };
        }
        let exact = Self {
            bytes: Box::from(bytes.as_slice()),
        };
        // The spare capacity may hold bytes a truncation left; fill it, so
        // the wipe reaches it, at the capacity it has (no reallocation).
        let capacity = bytes.capacity();
        bytes.resize(capacity, 0);
        wipe(&mut bytes);
        #[cfg(test)]
        tests::wiped::seen(&bytes);
        exact
    }

    /// The bytes, lent.
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.bytes
    }

    /// The number of bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether it holds no byte.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }
}

/// Zero `bytes` with volatile writes, which the compiler may not drop as
/// dead stores before a free.
fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.bytes);
        #[cfg(test)]
        tests::wiped::seen(&self.bytes);
    }
}

impl From<Vec<u8>> for Secret {
    fn from(bytes: Vec<u8>) -> Self {
        Self::new(bytes)
    }
}

impl From<String> for Secret {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&[u8]> for Secret {
    fn from(bytes: &[u8]) -> Self {
        Self::new(bytes)
    }
}

impl From<&str> for Secret {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl PartialEq for Secret {
    /// Equal lengths and equal bytes. For one length it reads every byte
    /// and folds the differences, with no early return (each step behind
    /// `black_box`, best effort); the lengths themselves are compared
    /// first, and may show in its time.
    fn eq(&self, other: &Self) -> bool {
        if self.bytes.len() != other.bytes.len() {
            return false;
        }
        let differs = self
            .bytes
            .iter()
            .zip(other.bytes.iter())
            .fold(0_u8, |acc, (a, b)| std::hint::black_box(acc | (a ^ b)));
        differs == 0
    }
}

impl Eq for Secret {}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// A Keychain item: a generic password, named by its service and its
/// account (host-seam note §4 (f)).
///
/// Its `Debug` shows the service and the account's length only: an
/// account name may be a person's address.
#[derive(Clone, PartialEq, Eq)]
pub struct KeychainItem {
    /// The item's service; `None` is the app's own: its bundle id, or
    /// `dev.kui.<binary name>` in a run with no bundle.
    pub service: Option<String>,
    /// The name the app keeps the item under (a user, a server).
    pub account: String,
}

impl KeychainItem {
    /// The app's item `account`, in the app's own service.
    #[must_use]
    pub fn new(account: impl Into<String>) -> Self {
        Self {
            service: None,
            account: account.into(),
        }
    }

    /// The same item, in `service` instead of the app's own.
    #[must_use]
    pub fn in_service(mut self, service: impl Into<String>) -> Self {
        self.service = Some(service.into());
        self
    }

    /// Whether it names an item: an account that is not empty, and a
    /// service, when given, that is not empty either. Every executor, the
    /// fake's included, checks it first.
    ///
    /// # Errors
    ///
    /// `Invalid`, saying which rule failed.
    pub fn check(&self) -> Result<(), HostError> {
        if self.account.is_empty() {
            return Err(HostError::Invalid("the Keychain account is empty"));
        }
        if self.service.as_deref() == Some("") {
            return Err(HostError::Invalid("the Keychain service is empty"));
        }
        Ok(())
    }
}

impl fmt::Debug for KeychainItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeychainItem")
            .field("service", &self.service)
            .field("account_len", &self.account.len())
            .finish()
    }
}

/// Store a secret in the Keychain (host-seam note §4 (f)): the item's
/// secret is replaced, or the item is added when there is none. Answers
/// `()`.
///
/// An empty secret is refused (`Invalid`, [`KeychainOp::check`]): delete
/// the item instead ([`DeleteSecret`]).
///
/// It runs on the host worker, as every Keychain call does: a call can wait
/// on a system prompt (the user asked whether this app may use the item),
/// and the requests behind it wait too. An ad hoc signed build is a new
/// code identity at every rebuild, so macOS asks again for the items an
/// earlier build stored: sign Keychain work with a stable identity (the
/// bundle tool's `--sign`).
///
/// **A write from a view lives as long as the view's state.** One started
/// through kui-core's `HostCall` and still queued when the state goes (the
/// state removed, its window closed) is dropped unrun, as every view's
/// request is (host-seam note §3.2). A write that must land is sent for its
/// effect: kui-core's `Lease::host_send`, or the app scope's `HostHandle`.
/// Those run even after the window closes: at quit the worker serves what
/// is queued before it stops, within the exit's budget.
#[derive(Debug, PartialEq, Eq)]
pub struct StoreSecret {
    /// The item.
    pub item: KeychainItem,
    /// Its new secret.
    pub secret: Secret,
}

impl StoreSecret {
    /// Store `secret` as the app's item `account`.
    #[must_use]
    pub fn new(account: impl Into<String>, secret: impl Into<Secret>) -> Self {
        Self {
            item: KeychainItem::new(account),
            secret: secret.into(),
        }
    }

    /// The same store, in `service` instead of the app's own.
    #[must_use]
    pub fn in_service(mut self, service: impl Into<String>) -> Self {
        self.item = self.item.in_service(service);
        self
    }
}

/// Read a secret from the Keychain (host-seam note §4 (f)). Answers
/// `Option<Secret>`: `None` when there is no such item.
///
/// Read secrets from a task, through the scope's `HostHandle` and its
/// future, and keep in a view only what it shows ("signed in"), never the
/// secret: a view's `Remote` keeps its last value, and its reply inbox keeps
/// the value it replaced until the next reply.
#[derive(Debug, PartialEq, Eq)]
pub struct ReadSecret {
    /// The item.
    pub item: KeychainItem,
}

impl ReadSecret {
    /// Read the app's item `account`.
    #[must_use]
    pub fn new(account: impl Into<String>) -> Self {
        Self {
            item: KeychainItem::new(account),
        }
    }

    /// The same read, in `service` instead of the app's own.
    #[must_use]
    pub fn in_service(mut self, service: impl Into<String>) -> Self {
        self.item = self.item.in_service(service);
        self
    }
}

/// Delete an item from the Keychain (host-seam note §4 (f)). Answers
/// `bool`: whether there was one. A delete from a view lives as long as
/// the view's state, as [`StoreSecret`] says.
#[derive(Debug, PartialEq, Eq)]
pub struct DeleteSecret {
    /// The item.
    pub item: KeychainItem,
}

impl DeleteSecret {
    /// Delete the app's item `account`.
    #[must_use]
    pub fn new(account: impl Into<String>) -> Self {
        Self {
            item: KeychainItem::new(account),
        }
    }

    /// The same delete, in `service` instead of the app's own.
    #[must_use]
    pub fn in_service(mut self, service: impl Into<String>) -> Self {
        self.item = self.item.in_service(service);
        self
    }
}

/// A Keychain request ([`HostRequest::Keychain`]).
#[derive(Debug, PartialEq, Eq)]
pub enum KeychainOp {
    /// [`StoreSecret`].
    Store(StoreSecret),
    /// [`ReadSecret`].
    Read(ReadSecret),
    /// [`DeleteSecret`].
    Delete(DeleteSecret),
}

impl KeychainOp {
    /// The item it names.
    #[must_use]
    pub const fn item(&self) -> &KeychainItem {
        match self {
            Self::Store(store) => &store.item,
            Self::Read(read) => &read.item,
            Self::Delete(delete) => &delete.item,
        }
    }

    /// Whether it can run: its item's check ([`KeychainItem::check`]), and
    /// for a store, a secret that is not empty. An empty secret is refused
    /// rather than stored, so the fake keychain and the system's answer
    /// alike (Security's round trip of a zero-length item is untested);
    /// delete the item instead. Every executor, the fake's included,
    /// checks it first.
    ///
    /// # Errors
    ///
    /// `Invalid`, saying which rule failed.
    pub fn check(&self) -> Result<(), HostError> {
        self.item().check()?;
        match self {
            Self::Store(store) if store.secret.is_empty() => {
                Err(HostError::Invalid("the Keychain secret is empty"))
            }
            _ => Ok(()),
        }
    }
}

/// A request app code may start, naming the type of its answer.
///
/// kui-core's `HostCall<Self::Answer>`, `Lease::host_send` and kui-host's
/// `HostHandle` take only these. **Sealed:** only this crate's request
/// kinds ([`OpenUrl`], [`Reveal`], [`Activate`], [`DragWindow`],
/// [`TitleBarAction`], the panels' [`OpenPanel`] and [`SavePanel`], and
/// the Keychain's
/// [`StoreSecret`], [`ReadSecret`] and [`DeleteSecret`]) implement it,
/// each with the answer its request gives, so a request can be paired with
/// no other answer type, and no `Ask` is a [`HostRequest::Cancel`]: only
/// the seam ends a request, for the requester that started it.
///
/// ```compile_fail
/// // Outside this crate the seal cannot be named, so no other type is an
/// // `Ask`.
/// use kui_types::host::{Ask, HostRequest};
/// struct Mine;
/// impl kui_types::host::sealed::Request for Mine {
///     fn into_request(self) -> HostRequest {
///         HostRequest::from_ask(kui_types::host::Activate)
///     }
/// }
/// impl Ask for Mine {
///     type Answer = ();
/// }
/// ```
///
/// ```compile_fail
/// // Nor can it implement `Ask` alone: the seal is a bound of `Ask`.
/// struct Mine;
/// impl kui_types::host::Ask for Mine {
///     type Answer = ();
/// }
/// ```
pub trait Ask: sealed::Request + Send + 'static {
    /// The answer's type, converted from the [`HostReply`] on the
    /// answering thread.
    type Answer: FromReply;
}

/// The seals: public traits no other crate can name.
mod sealed {
    use super::{HostJob, HostRequest, Ticket};

    /// Seals [`super::Ask`]: the request an `Ask` starts.
    pub trait Request {
        /// The request, never a cancel.
        fn into_request(self) -> HostRequest;
    }

    /// Seals [`super::JobList`].
    pub trait Jobs {
        /// The place of the job with `ticket`, if it waits here.
        fn position_of(&self, ticket: Ticket) -> Option<usize>;
        /// Take out the job at `at`, keeping the others' order.
        fn remove_at(&mut self, at: usize) -> Option<HostJob>;
        /// Queue `job` last.
        fn push_last(&mut self, job: HostJob);
    }
}

impl sealed::Request for OpenUrl {
    fn into_request(self) -> HostRequest {
        HostRequest::OpenUrl(self)
    }
}

impl sealed::Request for Reveal {
    fn into_request(self) -> HostRequest {
        HostRequest::Reveal(self)
    }
}

impl sealed::Request for Activate {
    fn into_request(self) -> HostRequest {
        HostRequest::Activate(self)
    }
}

impl sealed::Request for DragWindow {
    fn into_request(self) -> HostRequest {
        HostRequest::DragWindow(self)
    }
}

impl sealed::Request for TitleBarAction {
    fn into_request(self) -> HostRequest {
        HostRequest::TitleBarAction(self)
    }
}

impl Ask for OpenUrl {
    type Answer = ();
}

impl Ask for Reveal {
    type Answer = ();
}

impl Ask for Activate {
    type Answer = ();
}

impl Ask for DragWindow {
    type Answer = ();
}

impl Ask for TitleBarAction {
    type Answer = ();
}

impl sealed::Request for OpenPanel {
    fn into_request(self) -> HostRequest {
        HostRequest::OpenPanel(self)
    }
}

impl sealed::Request for SavePanel {
    fn into_request(self) -> HostRequest {
        HostRequest::SavePanel(self)
    }
}

impl Ask for OpenPanel {
    type Answer = Vec<PathBuf>;
}

impl Ask for SavePanel {
    type Answer = Option<PathBuf>;
}

impl sealed::Request for StoreSecret {
    fn into_request(self) -> HostRequest {
        HostRequest::Keychain(KeychainOp::Store(self))
    }
}

impl sealed::Request for ReadSecret {
    fn into_request(self) -> HostRequest {
        HostRequest::Keychain(KeychainOp::Read(self))
    }
}

impl sealed::Request for DeleteSecret {
    fn into_request(self) -> HostRequest {
        HostRequest::Keychain(KeychainOp::Delete(self))
    }
}

impl Ask for StoreSecret {
    type Answer = ();
}

impl Ask for ReadSecret {
    type Answer = Option<Secret>;
}

impl Ask for DeleteSecret {
    type Answer = bool;
}

/// A queue a job enters through [`HostJob::queue_into`]: a `Vec` (a
/// window's outbox) or a `VecDeque` (kui-host's job queues, popped at the
/// front). Sealed: only these two.
pub trait JobList: sealed::Jobs {}

impl sealed::Jobs for Vec<HostJob> {
    fn position_of(&self, ticket: Ticket) -> Option<usize> {
        self.iter().position(|job| job.ticket == ticket)
    }

    fn remove_at(&mut self, at: usize) -> Option<HostJob> {
        (at < self.len()).then(|| self.remove(at))
    }

    fn push_last(&mut self, job: HostJob) {
        self.push(job);
    }
}

impl JobList for Vec<HostJob> {}

impl sealed::Jobs for VecDeque<HostJob> {
    fn position_of(&self, ticket: Ticket) -> Option<usize> {
        self.iter().position(|job| job.ticket == ticket)
    }

    fn remove_at(&mut self, at: usize) -> Option<HostJob> {
        self.remove(at)
    }

    fn push_last(&mut self, job: HostJob) {
        self.push_back(job);
    }
}

impl JobList for VecDeque<HostJob> {}

/// A one-off piece of OS work with an optional answer. Requests queue in
/// order; none replaces another (host calls, the newest-wins state, are
/// kui-host's `HostCalls`).
#[non_exhaustive]
#[derive(Debug, PartialEq, Eq)]
pub enum HostRequest {
    /// Open a URL (§4 (c)). Answers [`HostReply::Done`].
    OpenUrl(OpenUrl),
    /// Show files in the Finder (§4 (c)). Answers [`HostReply::Done`].
    Reveal(Reveal),
    /// Bring the app forward (§4 (c)). Answers [`HostReply::Done`].
    Activate(Activate),
    /// Move the asking window with the pointer. Answers
    /// [`HostReply::Done`], whether or not the button was still down.
    DragWindow(DragWindow),
    /// The user's double-click action on the asking window. Answers
    /// [`HostReply::Done`].
    TitleBarAction(TitleBarAction),
    /// Pick files or folders to open (§4 (e)). Answers
    /// [`HostReply::Paths`].
    OpenPanel(OpenPanel),
    /// Pick where to save (§4 (e)). Answers [`HostReply::Path`].
    SavePanel(SavePanel),
    /// Store, read or delete a Keychain item (§4 (f)), on the worker.
    /// Answers [`HostReply::Done`], [`HostReply::Secret`] or
    /// [`HostReply::Deleted`].
    Keychain(KeychainOp),
    /// End request `ticket`'s work, on `on`, the executor that runs it. A
    /// cancel whose request still waits in a queue removes it there
    /// ([`HostJob::queue_into`]); one that reaches the executor ends what it
    /// can, and work already handed to the OS may still finish. A cancel
    /// for a ticket the executor no longer holds does nothing. It has no
    /// answer. Only the seam makes one (no [`Ask`]).
    Cancel {
        /// The request to end.
        ticket: Ticket,
        /// Its executor, which this cancel goes to.
        on: Executor,
        /// Whether it wakes its executor when it finds its request gone
        /// from the queues: set for a request the executor can end while
        /// it runs ([`HostRequest::ends_while_running`]: a panel showing).
        /// Any other cancel waits, inert, for the executor's next pass,
        /// since no executor can take that work back.
        wakes: bool,
    },
}

impl HostRequest {
    /// The request `ask` starts: never a cancel (no [`Ask`] is one).
    #[must_use]
    pub fn from_ask(ask: impl Ask) -> Self {
        sealed::Request::into_request(ask)
    }

    /// The executor this request runs on.
    #[must_use]
    pub const fn executor(&self) -> Executor {
        match self {
            Self::OpenUrl(_)
            | Self::Reveal(_)
            | Self::Activate(_)
            | Self::DragWindow(_)
            | Self::TitleBarAction(_)
            | Self::OpenPanel(_)
            | Self::SavePanel(_) => Executor::Main,
            Self::Keychain(_) => Executor::Worker,
            Self::Cancel { on, .. } => *on,
        }
    }

    /// Whether its executor can end its work while it runs: a panel, which
    /// a cancel closes as it shows. A cancel of it wakes the executor
    /// (`Cancel`'s `wakes`); every other request's work, once started, is
    /// the OS's.
    #[must_use]
    pub const fn ends_while_running(&self) -> bool {
        matches!(self, Self::OpenPanel(_) | Self::SavePanel(_))
    }

    /// A cancel of this request, `ticket`: to its executor, waking it when
    /// the executor can end the work ([`Self::ends_while_running`]).
    #[must_use]
    pub const fn cancel_of(&self, ticket: Ticket) -> Self {
        Self::Cancel {
            ticket,
            on: self.executor(),
            wakes: self.ends_while_running(),
        }
    }

    /// The request's own check ([`OpenUrl::check`], [`Reveal::check`],
    /// [`KeychainOp::check`]), which every executor makes before it runs
    /// anything, so the fake host and the system host refuse alike.
    ///
    /// # Errors
    ///
    /// The check's `Invalid`.
    pub fn check(&self) -> Result<(), HostError> {
        match self {
            Self::OpenUrl(open) => open.check(),
            Self::Reveal(reveal) => reveal.check(),
            Self::OpenPanel(panel) => panel.check(),
            Self::SavePanel(panel) => panel.check(),
            Self::Keychain(op) => op.check(),
            Self::Activate(_)
            | Self::DragWindow(_)
            | Self::TitleBarAction(_)
            | Self::Cancel { .. } => Ok(()),
        }
    }
}

impl From<StoreSecret> for HostRequest {
    fn from(store: StoreSecret) -> Self {
        Self::Keychain(KeychainOp::Store(store))
    }
}

impl From<ReadSecret> for HostRequest {
    fn from(read: ReadSecret) -> Self {
        Self::Keychain(KeychainOp::Read(read))
    }
}

impl From<DeleteSecret> for HostRequest {
    fn from(delete: DeleteSecret) -> Self {
        Self::Keychain(KeychainOp::Delete(delete))
    }
}

impl From<OpenUrl> for HostRequest {
    fn from(open: OpenUrl) -> Self {
        Self::OpenUrl(open)
    }
}

impl From<Reveal> for HostRequest {
    fn from(reveal: Reveal) -> Self {
        Self::Reveal(reveal)
    }
}

impl From<Activate> for HostRequest {
    fn from(activate: Activate) -> Self {
        Self::Activate(activate)
    }
}

impl From<DragWindow> for HostRequest {
    fn from(drag: DragWindow) -> Self {
        Self::DragWindow(drag)
    }
}

impl From<TitleBarAction> for HostRequest {
    fn from(action: TitleBarAction) -> Self {
        Self::TitleBarAction(action)
    }
}

impl From<OpenPanel> for HostRequest {
    fn from(panel: OpenPanel) -> Self {
        Self::OpenPanel(panel)
    }
}

impl From<SavePanel> for HostRequest {
    fn from(panel: SavePanel) -> Self {
        Self::SavePanel(panel)
    }
}

/// A request's answer. A user's Cancel in a panel is an answer (an empty
/// one), not an error.
#[non_exhaustive]
#[derive(Debug, PartialEq, Eq)]
pub enum HostReply {
    /// The work is done (open URL, reveal, activate, a Keychain store).
    Done,
    /// A Keychain read's secret; `None` when there is no such item.
    Secret(Option<Secret>),
    /// Whether a Keychain delete found an item to delete.
    Deleted(bool),
    /// An open panel's picks; empty when the user cancelled.
    Paths(Vec<PathBuf>),
    /// A save panel's pick; `None` when the user cancelled.
    Path(Option<PathBuf>),
}

/// Why a request gave no answer.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostError {
    /// No such service in this build or on this OS.
    Unsupported,
    /// The host had ended: the request was never sent.
    Closed,
    /// The work ended without an answer.
    Lost,
    /// A sheet with no window to attach to.
    NoWindow,
    /// A sheet already shows on that window.
    Busy,
    /// A malformed request, such as a URL that does not parse.
    Invalid(&'static str),
    /// No app opens this URL.
    NoHandler,
    /// The user or the system refused.
    Denied,
    /// The call needs a prompt the system will not show.
    NotAllowed,
    /// Any other OS status.
    Os(i64),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("the service is not supported here"),
            Self::Closed => f.write_str("the host had ended; the request was never sent"),
            Self::Lost => f.write_str("the work ended without an answer"),
            Self::NoWindow => f.write_str("no window to attach the sheet to"),
            Self::Busy => f.write_str("a sheet already shows on that window"),
            Self::Invalid(why) => write!(f, "invalid request: {why}"),
            Self::NoHandler => f.write_str("no app opens this URL"),
            Self::Denied => f.write_str("refused"),
            Self::NotAllowed => f.write_str("the system will not show the prompt this needs"),
            Self::Os(status) => write!(f, "OS status {status}"),
        }
    }
}

impl std::error::Error for HostError {}

/// The typed answer a call wants, converted from the [`HostReply`] on the
/// answering thread, never the UI thread.
pub trait FromReply: Sized + Send + 'static {
    /// The answer in `reply`.
    ///
    /// # Errors
    ///
    /// When `reply` is of another kind than this type's (a host bug).
    fn from_reply(reply: HostReply) -> Result<Self, HostError>;
}

/// A reply of another kind than the answer's type: a host bug.
const OTHER_KIND: HostError = HostError::Invalid("the host answered with another kind of reply");

impl FromReply for () {
    fn from_reply(reply: HostReply) -> Result<Self, HostError> {
        match reply {
            HostReply::Done => Ok(()),
            HostReply::Secret(_)
            | HostReply::Deleted(_)
            | HostReply::Paths(_)
            | HostReply::Path(_) => Err(OTHER_KIND),
        }
    }
}

impl FromReply for Option<Secret> {
    fn from_reply(reply: HostReply) -> Result<Self, HostError> {
        match reply {
            HostReply::Secret(secret) => Ok(secret),
            HostReply::Done | HostReply::Deleted(_) | HostReply::Paths(_) | HostReply::Path(_) => {
                Err(OTHER_KIND)
            }
        }
    }
}

impl FromReply for bool {
    fn from_reply(reply: HostReply) -> Result<Self, HostError> {
        match reply {
            HostReply::Deleted(found) => Ok(found),
            HostReply::Done | HostReply::Secret(_) | HostReply::Paths(_) | HostReply::Path(_) => {
                Err(OTHER_KIND)
            }
        }
    }
}

impl FromReply for Vec<PathBuf> {
    fn from_reply(reply: HostReply) -> Result<Self, HostError> {
        match reply {
            HostReply::Paths(paths) => Ok(paths),
            HostReply::Done | HostReply::Secret(_) | HostReply::Deleted(_) | HostReply::Path(_) => {
                Err(OTHER_KIND)
            }
        }
    }
}

impl FromReply for Option<PathBuf> {
    fn from_reply(reply: HostReply) -> Result<Self, HostError> {
        match reply {
            HostReply::Path(path) => Ok(path),
            HostReply::Done
            | HostReply::Secret(_)
            | HostReply::Deleted(_)
            | HostReply::Paths(_) => Err(OTHER_KIND),
        }
    }
}

/// Where a reply goes: a window's reply inbox (kui-core's `HostCall`), or
/// any other waiter. It runs on the answering thread, so it must not block.
///
/// No cancel is sent once the requester has seen the answer, so an
/// executor delivers it only once the request's work has ended. A cancel
/// may still race an answer the requester has not seen: an executor
/// ignores a cancel for a ticket it no longer holds.
pub trait ReplySink: Send + 'static {
    /// Deliver `result`.
    fn reply(self: Box<Self>, result: Result<HostReply, HostError>);

    /// Whether a requester can still take the answer. An executor asks
    /// just before it runs the job, and drops a job nobody wants unrun
    /// ([`HostJob::wanted`]): a view's request whose state has gone (the
    /// state removed, or its window closed, host-seam note §3.2's
    /// cancellation table) is cancelled, like the cancel its drop sends.
    /// By default a sink always wants its answer (a future cancels by its
    /// own drop; a send nobody waits on asked for the effect alone). It
    /// runs on the executor's thread, so it must be short and must not
    /// block.
    fn wanted(&self) -> bool {
        true
    }
}

/// A request on its way from the window that asked to the executor that
/// runs it.
///
/// **It answers once:** [`Self::answer`] gives the sink the result; a job
/// dropped with its sink still in it answers [`HostError::Lost`] as it
/// drops, on the dropping thread. [`Self::forget`] drops the sink
/// unanswered, for a cancelled job.
pub struct HostJob {
    /// The request's number.
    pub ticket: Ticket,
    /// The asking window's host id, set at the hand-off; `None` for a
    /// request from outside a window.
    pub window: Option<u64>,
    /// The request.
    pub request: HostRequest,
    /// Where its answer goes; `None` when nobody waits for one.
    pub reply: Option<Box<dyn ReplySink>>,
}

impl HostJob {
    /// A job for `request` with a new ticket, answered into `reply`.
    #[must_use]
    pub fn new(request: HostRequest, reply: Option<Box<dyn ReplySink>>) -> Self {
        Self {
            ticket: Ticket::next(),
            window: None,
            request,
            reply,
        }
    }

    /// The executor it runs on.
    #[must_use]
    pub const fn executor(&self) -> Executor {
        self.request.executor()
    }

    /// Answer `result`. Returns whether a sink took it (false when nobody
    /// waits, or it was answered or forgotten before).
    ///
    /// No cancel is sent once the requester has seen the answer, so answer
    /// only once the request's work has ended. A cancel may still race the
    /// answer: an executor ignores a cancel for a ticket it no longer
    /// holds.
    pub fn answer(mut self, result: Result<HostReply, HostError>) -> bool {
        self.reply.take().is_some_and(|sink| {
            sink.reply(result);
            true
        })
    }

    /// Drop the sink unanswered: the job was cancelled, and its requester
    /// no longer waits.
    pub fn forget(&mut self) {
        self.reply = None;
    }

    /// Queue this job at the end of `jobs`, unless it is a cancel whose
    /// request still waits there: then that request is taken out, in
    /// place, its sink dropped unanswered ([`Self::forget`]), and returned
    /// for the caller to drop past its lock; the cancel goes no further,
    /// and answers nothing (the seam's cancels carry no sink, and no
    /// [`Ask`] is a cancel).
    ///
    /// Every queue on a job's way takes jobs in through this, so a
    /// cancelled job still queued never runs, and an executor sees a
    /// cancel only for work that has left every queue. A cancel scans
    /// `jobs` once; any other job is one push.
    #[must_use = "the removed job is the caller's to drop, outside any lock"]
    pub fn queue_into(self, jobs: &mut impl JobList) -> Option<Self> {
        if let HostRequest::Cancel { ticket, .. } = self.request
            && let Some(mut removed) = jobs.position_of(ticket).and_then(|at| jobs.remove_at(at))
        {
            removed.forget();
            let mut cancel = self;
            cancel.forget();
            return Some(removed);
        }
        jobs.push_last(self);
        None
    }

    /// Whether it is a cancel ([`HostRequest::Cancel`]).
    #[must_use]
    pub const fn is_cancel(&self) -> bool {
        matches!(self.request, HostRequest::Cancel { .. })
    }

    /// Whether queued, it owes its executor a wake: a request does; a
    /// cancel only when marked to (`Cancel`'s `wakes`: a panel showing,
    /// which its executor can close). Any other cancel that reaches a
    /// queue names work already running, which no executor can take back.
    #[must_use]
    pub const fn owes_wake(&self) -> bool {
        match self.request {
            HostRequest::Cancel { wakes, .. } => wakes,
            _ => true,
        }
    }

    /// Whether it should still run: a job with no sink, or whose sink
    /// still has a requester ([`ReplySink::wanted`]). An executor drops a
    /// job that is not, unrun ([`Self::forget`] first: nobody waits).
    #[must_use]
    pub fn wanted(&self) -> bool {
        self.reply.as_ref().is_none_or(|sink| sink.wanted())
    }
}

impl Drop for HostJob {
    /// A job dropped unanswered answers `Lost`: no requester waits for
    /// ever.
    fn drop(&mut self) {
        if let Some(sink) = self.reply.take() {
            sink.reply(Err(HostError::Lost));
        }
    }
}

impl fmt::Debug for HostJob {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostJob")
            .field("ticket", &self.ticket)
            .field("window", &self.window)
            .field("request", &self.request)
            .field("reply", &self.reply.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// The drop observer: what each `Secret` held as its drop ended, just
    /// before its buffer is freed, on this thread.
    pub(super) mod wiped {
        use std::cell::RefCell;

        thread_local! {
            static SEEN: RefCell<Vec<Vec<u8>>> = const { RefCell::new(Vec::new()) };
        }

        /// Called by `Secret`'s drop, after its wipe, and by `Secret::new`
        /// after it wipes a loose buffer it copied from.
        pub(in super::super) fn seen(bytes: &[u8]) {
            SEEN.with(|seen| seen.borrow_mut().push(bytes.to_vec()));
        }

        /// What the drops on this thread saw since the last take.
        pub(in super::super) fn take() -> Vec<Vec<u8>> {
            SEEN.with(|seen| std::mem::take(&mut *seen.borrow_mut()))
        }
    }

    /// A secret's drop zeroes every byte before its buffer is freed: the
    /// drop observer reads the buffer after the wipe, still allocated.
    #[test]
    fn a_secret_zeroes_its_bytes_as_it_drops() {
        let _ = wiped::take();
        drop(Secret::new(b"s3cret token".to_vec()));
        drop(Secret::from("another"));
        assert_eq!(wiped::take(), [vec![0_u8; 12], vec![0_u8; 7]]);
    }

    /// A `Vec` with no spare capacity moves in, buffer and all; one with
    /// spare capacity is copied to an exact buffer, and the old one is
    /// zeroed whole, the spare bytes a truncation left included.
    #[test]
    fn a_secret_takes_an_exact_buffer_and_zeroes_a_loose_one() {
        let _ = wiped::take();
        let exact = b"exact".to_vec();
        let (at, len) = (exact.as_ptr(), exact.len());
        assert_eq!(exact.capacity(), len, "the test's premise");
        let secret = Secret::new(exact);
        assert_eq!(secret.expose().as_ptr(), at, "moved, not copied");
        assert_eq!(secret.len(), len);
        assert!(wiped::take().is_empty(), "no old buffer to wipe");

        let mut loose = Vec::with_capacity(32);
        loose.extend_from_slice(b"a longer secret");
        loose.truncate(4);
        let capacity = loose.capacity();
        let secret = Secret::new(loose);
        assert_eq!(
            wiped::take(),
            [vec![0_u8; capacity]],
            "the old buffer, its spare bytes included, zeroed as it goes"
        );
        assert_eq!(secret.expose(), b"a lo");
        assert!(!secret.is_empty());
        assert!(Secret::new(Vec::new()).is_empty());
    }

    /// Its `Debug` prints no byte and no length, nor does a request or a
    /// reply that holds it, nor a job carrying the request; an item shows
    /// its service but only the account's length.
    #[test]
    fn a_secrets_debug_prints_no_bytes() {
        let shown = format!("{:?}", Secret::from("s3cret"));
        assert_eq!(shown, "Secret(..)");
        let store = StoreSecret::new("someone@a.example", "s3cret").in_service("org.a.example");
        let job = format!("{:?}", HostJob::new(store.into(), None));
        assert!(!job.contains("s3cret"), "{job}");
        assert!(!job.contains("someone"), "{job}");
        assert!(job.contains("org.a.example"), "{job}");
        let reply = format!("{:?}", HostReply::Secret(Some(Secret::from("s3cret"))));
        assert!(!reply.contains("s3cret"), "{reply}");
    }

    /// Two secrets are equal when their bytes are; any difference, any
    /// length, makes them unequal.
    #[test]
    fn secrets_compare_by_their_bytes() {
        assert_eq!(Secret::from("abc"), Secret::from(b"abc".to_vec()));
        assert_ne!(Secret::from("abc"), Secret::from("abd"));
        assert_ne!(Secret::from("xbc"), Secret::from("abc"));
        assert_ne!(Secret::from("abc"), Secret::from("abcd"));
        assert_eq!(Secret::from(""), Secret::new(Vec::new()));
    }

    /// The Keychain's requests run on the worker, are checked for an
    /// account and a service that are not empty, and name their answers.
    #[test]
    fn keychain_requests_run_on_the_worker_and_name_their_answers() {
        fn answer<A: Ask<Answer = T>, T>(_: &A) {}
        let store = StoreSecret::new("user", "pw");
        let read = ReadSecret::new("user").in_service("org.a.example");
        let delete = DeleteSecret::new("user");
        answer::<_, ()>(&store);
        answer::<_, Option<Secret>>(&read);
        answer::<_, bool>(&delete);
        assert_eq!(read.item.service.as_deref(), Some("org.a.example"));
        assert_eq!(delete.item.service, None, "the app's own");
        for request in [
            HostRequest::from_ask(store),
            HostRequest::from(read),
            HostRequest::from(delete),
        ] {
            assert_eq!(request.executor(), Executor::Worker);
            assert_eq!(request.check(), Ok(()));
        }
        assert_eq!(
            HostRequest::from(ReadSecret::new("")).check(),
            Err(HostError::Invalid("the Keychain account is empty"))
        );
        assert_eq!(
            HostRequest::from(DeleteSecret::new("user").in_service("")).check(),
            Err(HostError::Invalid("the Keychain service is empty"))
        );
        assert_eq!(
            HostRequest::from(StoreSecret::new("user", "")).check(),
            Err(HostError::Invalid("the Keychain secret is empty")),
            "refused, so the fake and the system keychain agree"
        );
        assert_eq!(
            HostRequest::from(StoreSecret::new("", "")).check(),
            Err(HostError::Invalid("the Keychain account is empty")),
            "the item's rules first"
        );
    }

    /// Each answer type takes its own reply kind, and refuses another as a
    /// host bug.
    #[test]
    fn each_answer_takes_its_own_reply_kind() {
        assert_eq!(<()>::from_reply(HostReply::Done), Ok(()));
        assert_eq!(
            <Option<Secret>>::from_reply(HostReply::Secret(Some(Secret::from("pw")))),
            Ok(Some(Secret::from("pw")))
        );
        assert_eq!(
            <Option<Secret>>::from_reply(HostReply::Secret(None)),
            Ok(None)
        );
        assert_eq!(bool::from_reply(HostReply::Deleted(true)), Ok(true));
        assert_eq!(<()>::from_reply(HostReply::Deleted(false)), Err(OTHER_KIND));
        assert_eq!(
            <Option<Secret>>::from_reply(HostReply::Done),
            Err(OTHER_KIND)
        );
        assert_eq!(bool::from_reply(HostReply::Secret(None)), Err(OTHER_KIND));
        // Every other pairing, so each answer refuses both kinds not its own.
        assert_eq!(<()>::from_reply(HostReply::Secret(None)), Err(OTHER_KIND));
        assert_eq!(
            <Option<Secret>>::from_reply(HostReply::Deleted(true)),
            Err(OTHER_KIND)
        );
        assert_eq!(bool::from_reply(HostReply::Done), Err(OTHER_KIND));
        let picked = vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")];
        assert_eq!(
            <Vec<PathBuf>>::from_reply(HostReply::Paths(picked.clone())),
            Ok(picked)
        );
        assert_eq!(
            <Vec<PathBuf>>::from_reply(HostReply::Paths(Vec::new())),
            Ok(Vec::new())
        );
        assert_eq!(
            <Option<PathBuf>>::from_reply(HostReply::Path(Some("/tmp/a".into()))),
            Ok(Some(PathBuf::from("/tmp/a")))
        );
        assert_eq!(
            <Option<PathBuf>>::from_reply(HostReply::Path(None)),
            Ok(None)
        );
        for other in [
            HostReply::Done,
            HostReply::Secret(None),
            HostReply::Deleted(true),
            HostReply::Path(None),
        ] {
            assert_eq!(<Vec<PathBuf>>::from_reply(other), Err(OTHER_KIND));
        }
        for other in [
            HostReply::Done,
            HostReply::Secret(None),
            HostReply::Deleted(true),
            HostReply::Paths(Vec::new()),
        ] {
            assert_eq!(<Option<PathBuf>>::from_reply(other), Err(OTHER_KIND));
        }
        for panel in [HostReply::Paths(Vec::new()), HostReply::Path(None)] {
            assert_eq!(<()>::from_reply(panel), Err(OTHER_KIND));
        }
        assert_eq!(
            <Option<Secret>>::from_reply(HostReply::Path(None)),
            Err(OTHER_KIND)
        );
        assert_eq!(
            bool::from_reply(HostReply::Paths(Vec::new())),
            Err(OTHER_KIND)
        );
    }

    /// What a recording sink was given.
    type Log = Arc<Mutex<Vec<Result<HostReply, HostError>>>>;

    /// A sink that records what it was given.
    struct Record(Log);

    impl ReplySink for Record {
        fn reply(self: Box<Self>, result: Result<HostReply, HostError>) {
            // Poison-tolerant: a failed assert holding the log must not
            // turn the held jobs' `Lost` answers into an abort.
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(result);
        }
    }

    fn recorded() -> (Box<Record>, Log) {
        let seen = Log::default();
        (Box::new(Record(Arc::clone(&seen))), seen)
    }

    #[test]
    fn tickets_are_new_each_time_and_never_zero() {
        let a = Ticket::next();
        let b = Ticket::next();
        assert!(b > a, "{a:?} then {b:?}");
        assert_ne!(a.get(), 0);
    }

    /// A job answers once: the answer goes to its sink, and its drop
    /// after that answers nothing more.
    #[test]
    fn a_job_answers_once() {
        let (sink, seen) = recorded();
        let job = HostJob::new(Activate.into(), Some(sink));
        assert!(job.answer(Ok(HostReply::Done)));
        assert_eq!(*seen.lock().unwrap(), [Ok(HostReply::Done)]);
    }

    /// A job dropped unanswered answers `Lost` as it drops; a forgotten
    /// one (a cancel's) answers nothing; one with no sink answers nothing.
    #[test]
    fn a_job_dropped_unanswered_answers_lost_unless_forgotten() {
        let (sink, seen) = recorded();
        drop(HostJob::new(Activate.into(), Some(sink)));
        assert_eq!(*seen.lock().unwrap(), [Err(HostError::Lost)]);

        let (sink, seen) = recorded();
        let mut job = HostJob::new(Activate.into(), Some(sink));
        job.forget();
        drop(job);
        assert!(seen.lock().unwrap().is_empty(), "a forgotten job is silent");

        let job = HostJob::new(Activate.into(), None);
        assert!(!job.answer(Ok(HostReply::Done)), "nobody waits");
    }

    #[test]
    fn each_request_names_its_executor() {
        assert_eq!(
            HostRequest::from(OpenUrl::web("https://a.example")).executor(),
            Executor::Main
        );
        assert_eq!(
            HostRequest::from(Reveal::new(["/tmp/a.csv"])).executor(),
            Executor::Main
        );
        assert_eq!(HostRequest::from(Activate).executor(), Executor::Main);
        // The window's own: AppKit's, on the main thread, and nothing that
        // a cancel ends while it runs.
        for window in [DragWindow.into(), HostRequest::from(TitleBarAction)] {
            assert_eq!(window.executor(), Executor::Main);
            assert!(!window.ends_while_running());
            assert_eq!(window.check(), Ok(()));
        }
        let ticket = Ticket::next();
        for on in [Executor::Main, Executor::Worker] {
            assert_eq!(
                HostRequest::Cancel {
                    ticket,
                    on,
                    wakes: false
                }
                .executor(),
                on
            );
        }
    }

    /// A cancel whose request still waits in the queue takes it out in
    /// place, unanswered, and is not queued; a cancel for a request no
    /// longer queued is queued; any other job is pushed.
    #[test]
    fn a_cancel_removes_its_request_still_queued() {
        let (sink_a, seen_a) = recorded();
        let (sink_c, seen_c) = recorded();
        let a = HostJob::new(Activate.into(), Some(sink_a));
        let b = HostJob::new(Reveal::new(["/tmp/b"]).into(), None);
        let c = HostJob::new(Activate.into(), Some(sink_c));
        let (ta, tb, tc) = (a.ticket, b.ticket, c.ticket);
        let cancel = |ticket| {
            HostJob::new(
                HostRequest::Cancel {
                    ticket,
                    on: Executor::Main,
                    wakes: false,
                },
                None,
            )
        };
        let mut jobs = Vec::new();
        for job in [a, b, c] {
            assert!(job.queue_into(&mut jobs).is_none(), "pushed");
        }
        let removed = cancel(ta).queue_into(&mut jobs).expect("a was queued");
        assert_eq!(removed.ticket, ta);
        assert!(removed.reply.is_none(), "forgotten");
        drop(removed);
        assert!(seen_a.lock().unwrap().is_empty(), "removed unanswered");
        assert_eq!(
            jobs.iter().map(|job| job.ticket).collect::<Vec<_>>(),
            [tb, tc],
            "the order of the rest kept"
        );
        // A cancel for a request that has left this queue goes on.
        let gone = Ticket::next();
        assert!(cancel(gone).queue_into(&mut jobs).is_none());
        assert_eq!(jobs.len(), 3);
        assert!(matches!(
            jobs[2].request,
            HostRequest::Cancel { ticket, .. } if ticket == gone
        ));
        drop(jobs);
        assert_eq!(*seen_c.lock().unwrap(), [Err(HostError::Lost)]);
    }

    /// kui-host's queues are `VecDeque`s: the same rule, the same order.
    #[test]
    fn a_cancel_removes_its_request_from_a_deque_in_place() {
        let (a, b, c) = (
            HostJob::new(Activate.into(), None),
            HostJob::new(Activate.into(), None),
            HostJob::new(Activate.into(), None),
        );
        let (ta, tb, tc) = (a.ticket, b.ticket, c.ticket);
        let cancel = |ticket| {
            HostJob::new(
                HostRequest::Cancel {
                    ticket,
                    on: Executor::Main,
                    wakes: false,
                },
                None,
            )
        };
        let mut jobs = VecDeque::new();
        for job in [a, b, c] {
            assert!(job.queue_into(&mut jobs).is_none(), "pushed");
        }
        let removed = cancel(tb).queue_into(&mut jobs).expect("b was queued");
        assert_eq!(removed.ticket, tb);
        assert_eq!(
            jobs.iter().map(|job| job.ticket).collect::<Vec<_>>(),
            [ta, tc],
            "the order of the rest kept"
        );
        let gone = Ticket::next();
        assert!(cancel(gone).queue_into(&mut jobs).is_none());
        assert!(jobs.back().is_some_and(HostJob::is_cancel), "queued last");
        assert!(!jobs[0].is_cancel());
    }

    /// A cancel that removes its request answers nothing itself, even one
    /// built with a sink: it drops with the caller's lock held, where no
    /// sink may run.
    #[test]
    fn a_cancel_that_removes_its_request_answers_nothing() {
        let (sink, seen) = recorded();
        let a = HostJob::new(Activate.into(), None);
        let ticket = a.ticket;
        let mut jobs = Vec::new();
        assert!(a.queue_into(&mut jobs).is_none());
        let cancel = HostJob::new(
            HostRequest::Cancel {
                ticket,
                on: Executor::Main,
                wakes: false,
            },
            Some(sink),
        );
        assert!(cancel.queue_into(&mut jobs).is_some());
        assert!(jobs.is_empty());
        assert!(seen.lock().unwrap().is_empty(), "the cancel was silent");
    }

    /// A reveal needs a file, and each path absolute and in UTF-8; the
    /// request's check is its own.
    #[test]
    fn a_reveal_needs_absolute_utf8_files() {
        assert_eq!(Reveal::new(["/tmp/a", "/tmp/b.txt"]).check(), Ok(()));
        assert_eq!(
            Reveal::new(["/tmp/a", "b.txt"]).check(),
            Err(HostError::Invalid("a path is not absolute"))
        );
        let none = Reveal::new(Vec::<PathBuf>::new());
        assert_eq!(none.check(), Err(HostError::Invalid("no file to reveal")));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let bytes = std::ffi::OsStr::from_bytes(b"/tmp/\xff");
            assert_eq!(
                Reveal::new([bytes]).check(),
                Err(HostError::Invalid("a path is not UTF-8"))
            );
        }
        assert_eq!(
            HostRequest::from(none).check(),
            Err(HostError::Invalid("no file to reveal"))
        );
        assert_eq!(
            HostRequest::from(OpenUrl::web("a.example")).check(),
            OpenUrl::web("a.example").check()
        );
        assert_eq!(HostRequest::from(Activate).check(), Ok(()));
    }

    /// Each request type names its answer's type.
    #[test]
    fn each_ask_names_its_answer() {
        fn answer<A: Ask<Answer = ()>>(_: A) {}
        answer(OpenUrl::web("https://a.example"));
        answer(Reveal::new(["/tmp/a"]));
        answer(Activate);
        answer(DragWindow);
        answer(TitleBarAction);
        assert_eq!(
            HostRequest::from_ask(DragWindow),
            HostRequest::DragWindow(DragWindow)
        );
        assert_eq!(
            HostRequest::from_ask(TitleBarAction),
            HostRequest::TitleBarAction(TitleBarAction)
        );
        assert_eq!(
            HostRequest::from_ask(Reveal::new(["/tmp/a"])),
            HostRequest::Reveal(Reveal::new(["/tmp/a"]))
        );
        assert_eq!(
            HostRequest::from_ask(Activate),
            HostRequest::Activate(Activate)
        );
        fn paths<A: Ask<Answer = Vec<PathBuf>>>(_: A) {}
        fn path<A: Ask<Answer = Option<PathBuf>>>(_: A) {}
        paths(OpenPanel::files());
        path(SavePanel::new());
        assert_eq!(
            HostRequest::from_ask(OpenPanel::folders()),
            HostRequest::OpenPanel(OpenPanel::folders())
        );
        assert_eq!(
            HostRequest::from_ask(SavePanel::new().named("a.csv")),
            HostRequest::SavePanel(SavePanel::new().named("a.csv"))
        );
    }

    /// The panels run on the main thread, and only their cancels wake it:
    /// a cancel built for another request waits, inert, for the
    /// executor's next pass.
    #[test]
    fn only_a_panels_cancel_wakes_its_executor() {
        let ticket = Ticket::next();
        let open = HostRequest::from(OpenPanel::files());
        let save = HostRequest::from(SavePanel::new());
        for panel in [&open, &save] {
            assert_eq!(panel.executor(), Executor::Main);
            assert!(panel.ends_while_running());
            assert_eq!(
                panel.cancel_of(ticket),
                HostRequest::Cancel {
                    ticket,
                    on: Executor::Main,
                    wakes: true,
                }
            );
            assert!(HostJob::new(panel.cancel_of(ticket), None).owes_wake());
        }
        let others = [
            HostRequest::from(Activate),
            HostRequest::from(OpenUrl::web("https://a.example")),
            HostRequest::from(Reveal::new(["/tmp/a"])),
            HostRequest::from(ReadSecret::new("a")),
        ];
        for other in &others {
            assert!(!other.ends_while_running(), "{other:?}");
            let cancel = other.cancel_of(ticket);
            assert_eq!(cancel.executor(), other.executor());
            assert!(!HostJob::new(cancel, None).owes_wake(), "{other:?}");
        }
        assert!(
            HostJob::new(Activate.into(), None).owes_wake(),
            "a request wakes"
        );
    }

    #[test]
    fn a_panel_picks_something_from_an_absolute_folder_with_no_empty_type() {
        assert_eq!(OpenPanel::files().check(), Ok(()));
        assert_eq!(OpenPanel::folders().multiple().check(), Ok(()));
        let neither = OpenPanel {
            files: false,
            ..OpenPanel::files()
        };
        assert_eq!(
            neither.check(),
            Err(HostError::Invalid(
                "the panel picks neither files nor folders"
            ))
        );
        let typed = OpenPanel::files().of_types(["public.png", "csv", ".txt", "tar.gz"]);
        assert_eq!(typed.check(), Ok(()));
        for empty in ["", " ", "."] {
            assert_eq!(
                OpenPanel::files().of_types([empty]).check(),
                Err(HostError::Invalid("a type is empty")),
                "{empty:?}"
            );
            assert_eq!(
                SavePanel::new().of_types([empty]).check(),
                Err(HostError::Invalid("a type is empty")),
                "{empty:?}"
            );
        }
        assert_eq!(OpenPanel::files().in_directory("/tmp").check(), Ok(()));
        assert_eq!(
            OpenPanel::files().in_directory("tmp").check(),
            Err(HostError::Invalid("the directory is not absolute"))
        );
        assert_eq!(
            SavePanel::new().in_directory("tmp").check(),
            Err(HostError::Invalid("the directory is not absolute"))
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let lossy = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/\xff"));
            assert_eq!(
                OpenPanel::files().in_directory(lossy).check(),
                Err(HostError::Invalid("the directory is not UTF-8"))
            );
        }
        assert_eq!(SavePanel::new().named("a.csv").check(), Ok(()));
        assert_eq!(
            SavePanel::new().named("a/b.csv").check(),
            Err(HostError::Invalid("the name holds a '/'"))
        );
        assert_eq!(SavePanel::default(), SavePanel::new());
        assert!(SavePanel::new().create_folders);
        assert!(!SavePanel::new().no_new_folder().create_folders);
        let titled = OpenPanel::files().titled("Import").prompt("Import");
        assert_eq!(
            (titled.title.as_deref(), titled.prompt.as_deref()),
            (Some("Import"), Some("Import"))
        );
        // Every executor checks it: the request's own check is the panel's.
        assert_eq!(
            HostRequest::from(neither).check(),
            Err(HostError::Invalid(
                "the panel picks neither files nor folders"
            ))
        );
        assert_eq!(
            HostRequest::from(SavePanel::new().named("a/b")).check(),
            Err(HostError::Invalid("the name holds a '/'"))
        );
    }

    #[test]
    fn a_web_link_needs_http_or_https_and_a_host() {
        for ok in [
            "https://a.example",
            "HTTPS://a.example/path?q=1#top",
            "http://user:pw@a.example:8080/x",
            "http://[::1]:8080/",
            "https://a.example/%E2%82%AC",
        ] {
            assert_eq!(OpenUrl::web(ok).check(), Ok(()), "{ok}");
        }
        for (bad, why) in [
            ("file:///etc/hosts", "only an http or https URL opens here"),
            ("myapp://auth/done", "only an http or https URL opens here"),
            ("https:a.example", "the URL has no host"),
            ("https://", "the URL has no host"),
            ("https:///path", "the URL has no host"),
            ("https://user@:80/", "the URL has no host"),
            ("http://[]/", "the URL has no host"),
        ] {
            assert_eq!(
                OpenUrl::web(bad).check(),
                Err(HostError::Invalid(why)),
                "{bad}"
            );
        }
    }

    #[test]
    fn any_url_needs_a_scheme_and_no_character_to_encode() {
        for ok in [
            "myapp://auth/done?state=a1",
            "mailto:a@b.example",
            "x-y.z+1:rest",
        ] {
            assert_eq!(OpenUrl::any(ok).check(), Ok(()), "{ok}");
        }
        for (bad, why) in [
            ("", "the URL has no scheme"),
            ("no scheme here", "the URL has no scheme"),
            (":empty", "the URL has no scheme"),
            ("1http://a.example", "the URL has no scheme"),
            ("ht tp://a", "the URL has no scheme"),
            (
                "https://a.example/a b",
                "the URL has a character it must percent-encode",
            ),
            (
                "https://a.example/€",
                "the URL has a character it must percent-encode",
            ),
            (
                "https://a.example/%zz",
                "the URL has a character it must percent-encode",
            ),
            (
                "https://a.example/%4",
                "the URL has a character it must percent-encode",
            ),
            (
                "https://a.example/<x>",
                "the URL has a character it must percent-encode",
            ),
        ] {
            assert_eq!(
                OpenUrl::any(bad).check(),
                Err(HostError::Invalid(why)),
                "{bad}"
            );
        }
    }

    /// A link's `Debug` keeps its path and query (a token) out of logs.
    #[test]
    fn an_open_urls_debug_prints_no_url() {
        let shown = format!("{:?}", OpenUrl::web("https://a.example/link?token=s3cret"));
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(shown.contains("\"https\""), "{shown}");
        let job = format!(
            "{:?}",
            HostJob::new(OpenUrl::web("https://a.example/?t=s3cret").into(), None)
        );
        assert!(!job.contains("s3cret"), "{job}");
        // A malformed URL shows no scheme: what precedes its colon may be
        // a credential. (A user name before a password parses as a scheme,
        // and only the scheme shows.)
        for malformed in [
            "user:s3cret@a.example/x",
            "Bearer s3cret: x",
            "token=s3cret:x",
            "9s3cret:x",
        ] {
            let shown = format!("{:?}", OpenUrl::any(malformed));
            assert!(!shown.contains("s3cret"), "{shown}");
        }
    }

    #[test]
    fn host_errors_read_plainly() {
        assert_eq!(
            HostError::Invalid("the URL has no host").to_string(),
            "invalid request: the URL has no host"
        );
        assert_eq!(HostError::Os(-10814).to_string(), "OS status -10814");
    }
}
