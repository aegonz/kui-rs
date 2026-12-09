//! The app's Apple Events reach the app event route (host-seam note §3.4,
//! §4 (d), B4), on the main thread.
//!
//! The route's target is installed on the main thread only, so this test
//! runs without the test harness (`harness = false`): `main` is the
//! process's main thread. It makes the shared application with no Dock
//! icon (activation policy Prohibited), never runs it, and opens no window.
//! Events are dispatched through Foundation's Apple Event manager, as
//! AppKit dispatches one it receives. It checks, through the public API:
//! - a GetURL event and an open-documents event reach the route through the
//!   install made before the app finishes launching; they wait for the
//!   owner's `ready`, then arrive in order, the URL as sent and each file
//!   as its path (a space kept, an accented letter decomposed); the reply
//!   carries no error;
//! - after AppKit's `finishLaunching`, which sets its own open-documents
//!   handler over the one installed before it, both still reach the route
//!   (the install's launch observer sets it again), at the executor's pass;
//!   a single file not in a list is one file;
//! - an event with no direct object, a URL with no UTF-8 form (a lone
//!   UTF-16 surrogate: handled, nothing delivered), a URL over the limit,
//!   and a list longer than the limit (cut to it) are handled as the
//!   route's rules say;
//! - a second install while one is live is refused; the drop removes both
//!   handlers, and a later install works again.
//!
//! The route's own rules are kui-host's `app_events` unit tests; the
//! owner window's side is kui-app's `tests/app_events.rs`.

#[cfg(target_os = "macos")]
fn main() {
    mac::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("test result: ok. 0 passed; 0 failed; 0 ignored (macOS only)");
}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use kui_host::app::app_events::{AppEvent, MAX_FILES, MAX_URL_BYTES};
    use kui_host::app::host_seam::ProcessExecutor;
    use kui_host::app::ime_slot::ImeWake;
    use kui_types::host::HostJob;
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::{AnyClass, AnyObject, Sel};
    use objc2_06::{MainThreadMarker, class, msg_send, sel};
    use objc2_app_kit_03::{NSApplication, NSApplicationActivationPolicy};
    use objc2_foundation_03::{NSAppleEventManager, NSString, NSURL};

    /// `errAEEventNotHandled`: no handler took the event.
    const NOT_HANDLED: i16 = -1708;

    /// Counts the executor's wakes.
    #[derive(Default)]
    struct Wakes(AtomicU32);

    impl ImeWake for Wakes {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    type Seen = Rc<RefCell<Vec<AppEvent>>>;

    /// An event of `class` and `id` to this process.
    fn apple_event(class: &[u8; 4], id: &[u8; 4]) -> Retained<AnyObject> {
        let descriptor: &AnyClass = class!(NSAppleEventDescriptor);
        // SAFETY: Foundation's class methods, with their signatures:
        // `AEEventClass` and `AEEventID` are `u32` codes, `AEReturnID` an
        // `i16` (-1, kAutoGenerateReturnID) and `AETransactionID` an `i32`
        // (0, kAnyTransactionID).
        unsafe {
            let target: Retained<AnyObject> = msg_send![descriptor, currentProcessDescriptor];
            msg_send![
                descriptor,
                appleEventWithEventClass: u32::from_be_bytes(*class),
                eventID: u32::from_be_bytes(*id),
                targetDescriptor: &*target,
                returnID: -1_i16,
                transactionID: 0_i32
            ]
        }
    }

    /// Set `value` as `event`'s direct object (`'----'`).
    fn set_direct(event: &AnyObject, value: &AnyObject) {
        // SAFETY: the descriptor's method, with its signature: a
        // descriptor and a keyword (a `u32` code) in, nothing out.
        unsafe {
            let () = msg_send![
                event,
                setParamDescriptor: value,
                forKeyword: u32::from_be_bytes(*b"----")
            ];
        }
    }

    /// A GetURL event carrying `url`, or nothing.
    fn get_url(url: Option<&str>) -> Retained<AnyObject> {
        get_url_string(url.map(NSString::from_str).as_deref())
    }

    /// A GetURL event carrying `string`, or nothing.
    fn get_url_string(string: Option<&NSString>) -> Retained<AnyObject> {
        let event = apple_event(b"GURL", b"GURL");
        if let Some(string) = string {
            // SAFETY: Foundation's class method: a string in, a text
            // descriptor out.
            let value: Retained<AnyObject> =
                unsafe { msg_send![class!(NSAppleEventDescriptor), descriptorWithString: string] };
            set_direct(&event, &value);
        }
        event
    }

    /// A GetURL event whose string is a lone UTF-16 surrogate, kept as
    /// the event carries it: one UTF-16 unit, no UTF-8 form (its
    /// `UTF8String` is NULL).
    fn get_url_lone_surrogate() -> Retained<AnyObject> {
        let units = [0xD800_u16];
        // SAFETY: a pointer to `units.len()` UTF-16 units, copied into the
        // string.
        let string = unsafe {
            NSString::stringWithCharacters_length(NonNull::from(&units).cast(), units.len())
        };
        let event = get_url_string(Some(&string));
        // SAFETY: the descriptor's `paramDescriptorForKeyword:` and
        // `stringValue`, as the route reads them.
        let kept: Option<Retained<NSString>> = unsafe {
            let direct: Retained<AnyObject> =
                msg_send![&*event, paramDescriptorForKeyword: u32::from_be_bytes(*b"----")];
            msg_send![&*direct, stringValue]
        };
        let kept = kept.expect("the event carries a string");
        assert_eq!(
            (kept.length(), kept.len()),
            (1, 0),
            "the event keeps the lone surrogate: one UTF-16 unit, no UTF-8 form"
        );
        event
    }

    /// `path` as a file URL descriptor.
    fn file_descriptor(path: &Path) -> Retained<AnyObject> {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: Foundation's class method: a file URL in, a descriptor
        // out (macOS 10.11).
        unsafe { msg_send![class!(NSAppleEventDescriptor), descriptorWithFileURL: &*url] }
    }

    /// An open-documents event whose direct object is one file, not a
    /// list.
    fn open_document(path: &Path) -> Retained<AnyObject> {
        let event = apple_event(b"aevt", b"odoc");
        set_direct(&event, &file_descriptor(path));
        event
    }

    /// An open-documents event listing `paths` as file URLs.
    fn open_documents(paths: &[PathBuf]) -> Retained<AnyObject> {
        let event = apple_event(b"aevt", b"odoc");
        // SAFETY: Foundation's class method: an empty list descriptor.
        let list: Retained<AnyObject> =
            unsafe { msg_send![class!(NSAppleEventDescriptor), listDescriptor] };
        for path in paths {
            let item = file_descriptor(path);
            // SAFETY: the list's method, with its signature: a descriptor
            // and an `NSInteger` index in (0: the end of the list), nothing
            // out.
            unsafe {
                let () = msg_send![&*list, insertDescriptor: &*item, atIndex: 0_isize];
            }
        }
        set_direct(&event, &list);
        event
    }

    /// Whether `reply` carries an error (`'errn'`).
    fn has_error(reply: &AnyObject) -> bool {
        // SAFETY: the descriptor's method, with its signature: a keyword
        // (a `u32` code) in, a descriptor or nil out.
        let errn: Option<Retained<AnyObject>> =
            unsafe { msg_send![reply, paramDescriptorForKeyword: u32::from_be_bytes(*b"errn")] };
        errn.is_some()
    }

    /// Dispatch `event` to this process's handlers, as AppKit does for an
    /// event it receives, with a fresh reply. The manager's error, and
    /// whether a handler wrote one into the reply.
    fn dispatch(event: &AnyObject) -> (i16, bool) {
        let reply = apple_event(b"aevt", b"ansr");
        let manager = NSAppleEventManager::sharedAppleEventManager();
        // `aeDesc` returns a `const AEDesc *`, and the dispatch takes two
        // of them and a reference constant: sent through `objc_msgSend`
        // itself, so no struct encoding is checked.
        type AeDesc = unsafe extern "C" fn(*const AnyObject, Sel) -> *const c_void;
        type Dispatch = unsafe extern "C" fn(
            *const AnyObject,
            Sel,
            *const c_void,
            *mut c_void,
            *mut c_void,
        ) -> i16;
        let send = objc2_06::ffi::objc_msgSend as *const ();
        // SAFETY: `objc_msgSend` called with each method's own signature;
        // the descriptors outlive the call, and the reply is this call's
        // own.
        let error = unsafe {
            let ae_desc: AeDesc = std::mem::transmute(send);
            let dispatch: Dispatch = std::mem::transmute(send);
            let raw_event = ae_desc(event, sel!(aeDesc));
            let raw_reply = ae_desc(&raw const *reply, sel!(aeDesc)).cast_mut();
            let manager: &AnyObject = &manager;
            dispatch(
                manager,
                sel!(dispatchRawAppleEvent:withRawReply:handlerRefCon:),
                raw_event,
                raw_reply,
                std::ptr::null_mut(),
            )
        };
        (error, has_error(&reply))
    }

    /// An executor that runs nothing, its wakes counted.
    fn executor() -> (Rc<ProcessExecutor>, Arc<Wakes>) {
        let wakes = Arc::new(Wakes::default());
        let executor = ProcessExecutor::with_wake(
            Arc::clone(&wakes) as Arc<dyn ImeWake>,
            Box::new(|job: HostJob| drop(job)),
            Box::new(|job: HostJob| drop(job)),
        );
        (executor, wakes)
    }

    fn taken(seen: &Seen) -> Vec<AppEvent> {
        std::mem::take(&mut *seen.borrow_mut())
    }

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test's main is the main thread");
        let app = NSApplication::sharedApplication(mtm);
        // No Dock icon, no menu bar of its own: the app never runs.
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        autoreleasepool(|_| the_events_reach_the_route(&app));
        autoreleasepool(|_| one_at_a_time());
        println!("test app_events::one_at_a_time ... ok");
        println!("test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
    }

    /// Three checks in order on one install (`finishLaunching` runs once
    /// per process): each prints its line as it passes.
    fn the_events_reach_the_route(app: &NSApplication) {
        let (executor, wakes) = executor();
        let installed = executor
            .app_events()
            .install()
            .expect("installed on the main thread");
        // A space (percent-encoded in the URL) comes back as given; a
        // precomposed "é" comes back decomposed, as the file system calls
        // take it.
        let files = [
            PathBuf::from("/tmp/kui app events/caf\u{e9} first.csv"),
            PathBuf::from("/tmp/second.txt"),
        ];
        let received = [
            PathBuf::from("/tmp/kui app events/cafe\u{301} first.csv"),
            PathBuf::from("/tmp/second.txt"),
        ];
        // Before the app finishes launching, as a link that launches it
        // comes (before `applicationDidFinishLaunching:`).
        assert_eq!(
            dispatch(&get_url(Some("kuiproof://launch?n=2"))),
            (0, false),
            "the GetURL event is handled, with no error"
        );
        assert_eq!(
            dispatch(&open_documents(&files)),
            (0, false),
            "the open-documents event is handled, with no error"
        );
        executor.drain();
        assert_eq!(wakes.0.load(Ordering::Relaxed), 0, "held for the owner");
        let seen = Seen::default();
        let into = Rc::clone(&seen);
        executor
            .app_events()
            .ready(Some(Box::new(move |event| into.borrow_mut().push(event))));
        assert_eq!(
            taken(&seen),
            [
                AppEvent::OpenUrl("kuiproof://launch?n=2".to_owned()),
                AppEvent::OpenFiles(received.to_vec()),
            ],
            "at ready, in arrival order"
        );
        println!("test app_events::the_events_reach_the_route ... ok");

        // AppKit sets its own open-documents handler as it finishes
        // launching; the install's observer sets the route's again. A
        // single file, not in a list, is one file.
        app.finishLaunching();
        assert_eq!(dispatch(&open_document(&files[0])), (0, false));
        assert_eq!(dispatch(&get_url(Some("kuiproof://running"))), (0, false));
        assert_eq!(wakes.0.load(Ordering::Relaxed), 1, "one wake for both");
        assert!(taken(&seen).is_empty(), "they wait for the pass");
        executor.drain();
        assert_eq!(
            taken(&seen),
            [
                AppEvent::OpenFiles(received[..1].to_vec()),
                AppEvent::OpenUrl("kuiproof://running".to_owned()),
            ],
            "after finishLaunching, both still reach the route"
        );
        println!("test app_events::they_still_do_after_finish_launching ... ok");

        // The limits: no direct object is nothing, and so is a string with
        // no UTF-8 form (a lone surrogate); a URL over the limit is
        // dropped, one at it kept; a long list keeps its first paths.
        let at_limit = format!("kuiproof://{}", "a".repeat(MAX_URL_BYTES - 11));
        assert_eq!(dispatch(&get_url(None)), (0, false));
        assert_eq!(dispatch(&get_url_lone_surrogate()), (0, false));
        assert_eq!(
            dispatch(&get_url(Some(&format!("{at_limit}b")))),
            (0, false)
        );
        assert_eq!(dispatch(&get_url(Some(&at_limit))), (0, false));
        let many: Vec<PathBuf> = (0..MAX_FILES + 2)
            .map(|n| PathBuf::from(format!("/tmp/many/{n}.txt")))
            .collect();
        assert_eq!(dispatch(&open_documents(&many)), (0, false));
        executor.drain();
        assert_eq!(
            taken(&seen),
            [
                AppEvent::OpenUrl(at_limit),
                AppEvent::OpenFiles(many[..MAX_FILES].to_vec()),
            ]
        );
        assert_eq!(executor.app_events().dropped(), 0);
        println!("test app_events::the_limits_hold ... ok");
        drop(installed);
    }

    /// A second install while one is live is refused and leaves the first
    /// working; the drop removes both handlers; then another can install.
    fn one_at_a_time() {
        let (first, _) = executor();
        let (second, _) = executor();
        let installed = first.app_events().install().expect("installed");
        assert!(second.app_events().install().is_none(), "one at a time");
        let seen = Seen::default();
        let into = Rc::clone(&seen);
        first
            .app_events()
            .ready(Some(Box::new(move |event| into.borrow_mut().push(event))));
        assert_eq!(dispatch(&get_url(Some("kuiproof://one"))), (0, false));
        first.drain();
        assert_eq!(
            taken(&seen),
            [AppEvent::OpenUrl("kuiproof://one".to_owned())]
        );
        drop(installed);
        assert_eq!(dispatch(&get_url(Some("kuiproof://two"))).0, NOT_HANDLED);
        assert_eq!(
            dispatch(&open_documents(&[PathBuf::from("/tmp/x")])).0,
            NOT_HANDLED
        );
        first.drain();
        assert!(taken(&seen).is_empty(), "the drop removed both handlers");
        let again = second.app_events().install();
        assert!(again.is_some(), "installed again after the drop");
    }
}
