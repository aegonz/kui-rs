//! Open a URL in the default browser, reveal files in the Finder, bring
//! the app forward (host-seam note §4 (c)): the first services on the
//! seam. Main jobs, on the main thread, after the request's own check.
//!
//! - **Open URL.** The string is parsed with
//!   `URLWithString:encodingInvalidCharacters:` and `NO` (macOS 14, KUI's
//!   floor): plain `URLWithString:` percent-encodes invalid input for an app
//!   linked on the 14 SDK and returns a URL, so a malformed string would
//!   reach LaunchServices. A nil URL answers `Invalid`, and the scheme and
//!   host checks run again on the parsed URL. Then `NSWorkspace`'s
//!   asynchronous `openURL:configuration:completionHandler:`, with an open
//!   configuration that activates the browser: its completion runs on a
//!   private queue and answers there (`Done`, `NoHandler`, `Denied` or
//!   `Os`), never through the main thread.
//! - **Reveal.** `activateFileViewerSelectingURLs:` with a file URL for
//!   each path (absolute, by the request's check). Each URL is made with
//!   `fileURLWithPath:isDirectory:`, a trailing `/` saying which, so no
//!   path costs the main thread a file-system check. Answers `Done`.
//! - **Activate.** `NSApplication`'s `activate` (macOS 14): cooperative, so
//!   the OS may decline; it answers `Done` either way.
//!
//! The URL is never logged: it may carry a token.

use kui_types::host::{HostError, HostJob, HostReply, HostRequest, OpenUrl};
use objc2_06::MainThreadMarker;
use objc2_06::rc::Retained;
use objc2_app_kit_03::{
    NSApplication, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration,
};
use objc2_foundation_03::{NSArray, NSError, NSString, NSURL, ns_string};
use parking_lot::Mutex;

use crate::ns_string::utf8_of;

/// LaunchServices' `kLSApplicationNotFoundErr`: no app opens the URL.
const APPLICATION_NOT_FOUND: isize = -10814;

/// `userCanceledErr`: the user declined (the prompt to open an app).
const USER_CANCELED: isize = -128;

/// How deep an open's error is searched for a status it wraps.
const UNDERLYING_DEPTH: usize = 4;

/// Run one checked main job: an open URL, a reveal or an activate.
pub(super) fn run(job: HostJob) {
    let result = match &job.request {
        HostRequest::OpenUrl(open) => match parse(open) {
            // Answered by the completion handler, on its queue.
            Ok(url) => return open_url(&url, job),
            Err(error) => Err(error),
        },
        HostRequest::Reveal(reveal) => {
            reveal_paths(reveal.paths.iter().filter_map(|path| path.to_str()));
            Ok(HostReply::Done)
        }
        HostRequest::Activate(_) => {
            activate();
            Ok(HostReply::Done)
        }
        _ => Err(HostError::Unsupported),
    };
    super::answer(job, result);
}

/// `open`'s URL, parsed by Foundation with no percent-encoding of invalid
/// input, and checked again as parsed: a scheme, and for a web link http
/// or https with a host.
fn parse(open: &OpenUrl) -> Result<Retained<NSURL>, HostError> {
    let string = NSString::from_str(&open.url);
    let url = NSURL::URLWithString_encodingInvalidCharacters(&string, false)
        .ok_or(HostError::Invalid("the URL does not parse"))?;
    let Some(scheme) = url
        .scheme()
        .and_then(|scheme| utf8_of(&scheme, str::to_owned))
    else {
        return Err(HostError::Invalid("the URL has no scheme"));
    };
    if open.only_web {
        if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
            return Err(HostError::Invalid("only an http or https URL opens here"));
        }
        if url.host().is_none_or(|host| host.length() == 0) {
            return Err(HostError::Invalid("the URL has no host"));
        }
    }
    Ok(url)
}

/// Hand `url` to LaunchServices; `job` answers from the completion
/// handler, or `Lost` when the handler is dropped without running.
fn open_url(url: &NSURL, job: HostJob) {
    let configuration = NSWorkspaceOpenConfiguration::configuration();
    configuration.setActivates(true);
    let job = Mutex::new(Some(job));
    let completion = block2_06::RcBlock::new(
        move |_app: *mut NSRunningApplication, error: *mut NSError| {
            let Some(job) = job.lock().take() else {
                return;
            };
            // SAFETY: AppKit passes a valid `NSError` or null, alive for
            // the handler's call.
            let result = match unsafe { error.as_ref() } {
                None => Ok(HostReply::Done),
                Some(error) => Err(failure(error)),
            };
            super::answer(job, result);
        },
    );
    NSWorkspace::sharedWorkspace().openURL_configuration_completionHandler(
        url,
        &configuration,
        Some(&completion),
    );
}

/// The host error an open's `NSError` stands for: a LaunchServices status
/// KUI names (no app, the user declined), its own or one it wraps (up to
/// [`UNDERLYING_DEPTH`] deep); otherwise its code, with its domain logged
/// at debug (read checked, [`utf8_of`]: one with no UTF-8 form is logged
/// empty).
fn failure(error: &NSError) -> HostError {
    if let Some(named) = named_within(error, UNDERLYING_DEPTH) {
        return named;
    }
    let code = error.code();
    tracing::debug!(
        domain = %utf8_of(&error.domain(), str::to_owned).unwrap_or_default(),
        code,
        "an open failed"
    );
    HostError::Os(code as i64)
}

/// The status `error`, or an error it wraps `depth` levels down at most,
/// names.
fn named_within(error: &NSError, depth: usize) -> Option<HostError> {
    named_status(error).or_else(|| {
        let below = depth.checked_sub(1)?;
        error
            .underlyingErrors()
            .iter()
            .find_map(|underlying| named_within(&underlying, below))
    })
}

/// The host error a LaunchServices status names; `None` for any other
/// status or domain.
fn named_status(error: &NSError) -> Option<HostError> {
    if !error
        .domain()
        .isEqualToString(ns_string!("NSOSStatusErrorDomain"))
    {
        return None;
    }
    match error.code() {
        APPLICATION_NOT_FOUND => Some(HostError::NoHandler),
        USER_CANCELED => Some(HostError::Denied),
        _ => None,
    }
}

/// Show `paths` selected in the Finder.
fn reveal_paths<'a>(paths: impl Iterator<Item = &'a str>) {
    let urls: Vec<Retained<NSURL>> = paths
        .map(|path| {
            NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), path.ends_with('/'))
        })
        .collect();
    let urls = NSArray::from_retained_slice(&urls);
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&urls);
}

/// Ask to bring the app forward. On the main thread only; elsewhere (a
/// test thread) it does nothing.
fn activate() {
    if let Some(main) = MainThreadMarker::new() {
        NSApplication::sharedApplication(main).activate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by each test that reaches `failure`'s debug line, so they take
    /// turns: tracing caches a line's interest when it is first reached,
    /// and a first reach on another test's thread, with no subscriber, can
    /// overwrite the interest a subscriber set up at the same moment (the
    /// line was lost in 24 of 60 runs of these tests without it).
    static FAILURE_LINE: Mutex<()> = parking_lot::const_mutex(());

    /// Foundation's parse, with no percent-encoding, refuses what the
    /// kui-types check would let through to it, and the checks run again
    /// on the parsed URL. Nothing opens: only `parse` runs.
    #[test]
    fn the_parse_refuses_what_foundation_would_encode() {
        let ok = parse(&OpenUrl::web("https://a.example/path?q=1#top")).expect("parses");
        assert_eq!(
            ok.host()
                .and_then(|host| utf8_of(&host, str::to_owned))
                .as_deref(),
            Some("a.example")
        );
        assert!(parse(&OpenUrl::any("app-scheme:done?state=1")).is_ok());
        assert_eq!(
            parse(&OpenUrl::web("https://a.example/a b")).err(),
            Some(HostError::Invalid("the URL does not parse")),
        );
        assert_eq!(
            parse(&OpenUrl::web("https:///path")).err(),
            Some(HostError::Invalid("the URL has no host")),
        );
        assert_eq!(
            parse(&OpenUrl::web("file:///etc/hosts")).err(),
            Some(HostError::Invalid("only an http or https URL opens here")),
        );
    }

    /// LaunchServices' "no application" status is `NoHandler` and its
    /// "user cancelled" is `Denied`, in the status domain or wrapped as an
    /// underlying error; any other error is its code. A code alone, in
    /// another domain, names nothing.
    #[test]
    fn an_open_error_maps_to_its_host_error() {
        let _turn = FAILURE_LINE.lock();
        let status = NSString::from_str("NSOSStatusErrorDomain");
        let cocoa = NSString::from_str("NSCocoaErrorDomain");
        let none = NSError::new(APPLICATION_NOT_FOUND, &status);
        assert_eq!(failure(&none), HostError::NoHandler);
        assert_eq!(
            failure(&NSError::new(USER_CANCELED, &status)),
            HostError::Denied
        );
        assert_eq!(failure(&NSError::new(-50, &status)), HostError::Os(-50));
        assert_eq!(
            failure(&NSError::new(APPLICATION_NOT_FOUND, &cocoa)),
            HostError::Os(APPLICATION_NOT_FOUND as i64),
            "the code of another domain is not a status"
        );
        let key = NSString::from_str("NSUnderlyingError");
        let info = objc2_foundation_03::NSDictionary::<NSString, objc2_06::runtime::AnyObject>::from_slices(
            &[&*key],
            &[AsRef::<objc2_06::runtime::AnyObject>::as_ref(&*none)],
        );
        // SAFETY: the user info maps a string key to an object, as
        // `NSError` documents.
        let wrapped = unsafe { NSError::errorWithDomain_code_userInfo(&cocoa, 256, Some(&info)) };
        assert_eq!(failure(&wrapped), HostError::NoHandler);
        // Wrapped twice.
        let outer_info = objc2_foundation_03::NSDictionary::<NSString, objc2_06::runtime::AnyObject>::from_slices(
            &[&*key],
            &[AsRef::<objc2_06::runtime::AnyObject>::as_ref(&*wrapped)],
        );
        // SAFETY: as above.
        let twice = unsafe { NSError::errorWithDomain_code_userInfo(&cocoa, 4, Some(&outer_info)) };
        assert_eq!(failure(&twice), HostError::NoHandler);
    }

    /// An open error whose domain has no UTF-8 form (a lone surrogate,
    /// F-754) is its code, its domain logged empty. The unchecked
    /// conversion sliced the domain's NULL `UTF8String`: an abort.
    #[test]
    #[cfg_attr(not(debug_assertions), ignore = "debug events compiled out")]
    fn an_open_error_s_domain_with_no_utf8_form_is_logged_empty() {
        use crate::ns_string::of_units;
        use crate::ns_string::testing::{assert_lone, empty, logged};

        let _turn = FAILURE_LINE.lock();
        let error = NSError::new(7, &of_units(&[0xD800]));
        assert_lone(Some(&error.domain()), "the error's domain");
        let mut answer = None;
        let lines = logged(tracing::Level::DEBUG, || answer = Some(failure(&error)));
        assert_eq!(answer, Some(HostError::Os(7)));
        assert_eq!(lines.len(), 1, "one line: {lines:?}");
        assert!(empty(&lines[0], "domain"), "{lines:?}");
    }
}
