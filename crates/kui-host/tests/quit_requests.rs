//! The OS's quit requests reach the app's callback, on the main thread.
//!
//! The requests are installed on the main thread only, so this test runs
//! without the test harness (`harness = false`): `main` is the process's
//! main thread. It makes the shared application but never runs it and
//! opens no window. It checks, through `QuitRequests`' public API:
//! - the quit event is handled, and a second install while one is live is
//!   refused and leaves the first working;
//! - a quit Apple Event dispatched through Foundation's manager reaches the
//!   callback once and leaves no error in the reply, and an event of
//!   another id does not reach it;
//! - the callback is told why: a quit event whose quit reason is a logout,
//!   a restart or a shutdown is `QuitKind::System`, one with no reason or
//!   another reason is `QuitKind::Quit`;
//! - dropping the requests removes the handler (AppKit's is not put back:
//!   the process is about to exit) and the callback;
//! - a callback that drops its own requests runs to its end, and is
//!   dropped as its call returns, inside an autorelease pool or not.
//!
//! The menu bar's Quit item is `menu_bar.rs`'s.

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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use std::sync::Mutex;

    use kui_host::app::quit::{QuitKind, QuitRequests};
    use objc2_06::rc::Retained;
    use objc2_06::rc::autoreleasepool;
    use objc2_06::runtime::{AnyClass, AnyObject, Sel};
    use objc2_06::{ClassType, MainThreadMarker, class, define_class, msg_send, sel};
    use objc2_app_kit_03::NSApplication;
    use objc2_foundation_03::{NSAppleEventManager, NSObject};

    /// `errAEEventNotHandled`: no handler took the event.
    const NOT_HANDLED: i16 = -1708;

    /// An `'aevt'` event of `id` to this process.
    fn apple_event(id: &[u8; 4]) -> Retained<AnyObject> {
        let descriptor: &AnyClass = class!(NSAppleEventDescriptor);
        // SAFETY: Foundation's class methods, with their signatures:
        // `AEEventClass` and `AEEventID` are `u32` codes, `AEReturnID` an
        // `i16` (-1, kAutoGenerateReturnID) and `AETransactionID` an `i32`
        // (0, kAnyTransactionID).
        unsafe {
            let target: Retained<AnyObject> = msg_send![descriptor, currentProcessDescriptor];
            msg_send![
                descriptor,
                appleEventWithEventClass: u32::from_be_bytes(*b"aevt"),
                eventID: u32::from_be_bytes(*id),
                targetDescriptor: &*target,
                returnID: -1_i16,
                transactionID: 0_i32
            ]
        }
    }

    /// Whether `reply` carries an error (`'errn'`), which a logout reads as
    /// the app refusing to quit.
    fn has_error(reply: &AnyObject) -> bool {
        // SAFETY: the descriptor's method, with its signature: a keyword
        // (`AEKeyword`, a `u32` code) in, a descriptor or nil out.
        let errn: Option<Retained<AnyObject>> =
            unsafe { msg_send![reply, paramDescriptorForKeyword: u32::from_be_bytes(*b"errn")] };
        errn.is_some()
    }

    /// Dispatch an `'aevt'` event of `id` to this process's handlers, as
    /// AppKit does for an event it receives, with a fresh reply event
    /// (`'aevt'`/`'ansr'`, as the Apple Event Manager makes one). The
    /// manager's error, and whether a handler wrote one into the reply.
    fn dispatch(id: &[u8; 4]) -> (i16, bool) {
        dispatch_why(id, None)
    }

    /// How a quit reason is written into the event: as a type code
    /// (`'type'`) or as an enumerated one (`'enum'`).
    #[derive(Clone, Copy, Debug)]
    enum Shape {
        Type,
        Enum,
    }

    /// [`dispatch`], the event carrying `why` as its quit-reason attribute
    /// (`'why?'`) in `shape`, as the system's quit event for a logout, a
    /// restart or a shutdown does.
    fn dispatch_why(id: &[u8; 4], why: Option<(&[u8; 4], Shape)>) -> (i16, bool) {
        let (event, reply) = (apple_event(id), apple_event(b"ansr"));
        if let Some((why, shape)) = why {
            let why = u32::from_be_bytes(*why);
            // SAFETY: the descriptor's methods, with their signatures: a
            // `u32` code in and a descriptor out; a descriptor and a
            // keyword (a `u32` code) in, nothing out.
            unsafe {
                let code: Retained<AnyObject> = match shape {
                    Shape::Type => msg_send![
                        class!(NSAppleEventDescriptor),
                        descriptorWithTypeCode: why
                    ],
                    Shape::Enum => msg_send![
                        class!(NSAppleEventDescriptor),
                        descriptorWithEnumCode: why
                    ],
                };
                let () = msg_send![
                    &*event,
                    setAttributeDescriptor: &*code,
                    forKeyword: u32::from_be_bytes(*b"why?")
                ];
            }
        }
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
        // own, as a reply the manager makes is its handler's to write.
        let error = unsafe {
            let ae_desc: AeDesc = std::mem::transmute(send);
            let dispatch: Dispatch = std::mem::transmute(send);
            let event = ae_desc(&raw const *event, sel!(aeDesc));
            let raw_reply = ae_desc(&raw const *reply, sel!(aeDesc)).cast_mut();
            let manager: &AnyObject = &manager;
            dispatch(
                manager,
                sel!(dispatchRawAppleEvent:withRawReply:handlerRefCon:),
                event,
                raw_reply,
                std::ptr::null_mut(),
            )
        };
        (error, has_error(&reply))
    }

    /// Write an error into `reply`, as a handler that refuses its event
    /// does.
    fn refuse(reply: &AnyObject) {
        // SAFETY: the descriptor's methods, with their signatures: an
        // `i32` in and a descriptor out; a descriptor and a keyword (a
        // `u32` code) in, nothing out.
        unsafe {
            let code: Retained<AnyObject> =
                msg_send![class!(NSAppleEventDescriptor), descriptorWithInt32: -128_i32];
            let () = msg_send![
                reply,
                setParamDescriptor: &*code,
                forKeyword: u32::from_be_bytes(*b"errn")
            ];
        }
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; the one method
        // writes into the reply it is given and keeps nothing.
        #[unsafe(super(NSObject))]
        #[name = "KuiTestRefuser"]
        struct Refuser;

        impl Refuser {
            /// An event handler that refuses its event.
            #[unsafe(method(refuseEvent:withReplyEvent:))]
            fn refuse_event(&self, _event: Option<&AnyObject>, reply: Option<&AnyObject>) {
                if let Some(reply) = reply {
                    refuse(reply);
                }
            }
        }
    );

    /// Dispatch `'aevt'`/`'kuiy'` to a handler that refuses it, as
    /// [`dispatch`] does the others.
    fn dispatch_refused() -> (i16, bool) {
        // SAFETY: `new` on an NSObject subclass with no ivars.
        let refuser: Retained<AnyObject> = unsafe { msg_send![Refuser::class(), new] };
        let manager = NSAppleEventManager::sharedAppleEventManager();
        let (class, id) = (u32::from_be_bytes(*b"aevt"), u32::from_be_bytes(*b"kuiy"));
        // SAFETY: the manager's methods with their signatures (a handler
        // whose method takes the event and the reply, `u32` codes); the
        // handler is removed before it drops.
        unsafe {
            let () = msg_send![
                &*manager,
                setEventHandler: &*refuser,
                andSelector: sel!(refuseEvent:withReplyEvent:),
                forEventClass: class,
                andEventID: id
            ];
        }
        let got = dispatch(b"kuiy");
        // SAFETY: as above.
        unsafe {
            let () = msg_send![&*manager, removeEventHandlerForEventClass: class, andEventID: id];
        }
        got
    }

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test's main is the main thread");
        let _app = NSApplication::sharedApplication(mtm);
        autoreleasepool(|_| one_at_a_time());
        println!("test quit_requests::one_at_a_time ... ok");
        let calls = Arc::new(AtomicUsize::new(0));
        // A pool around the requests' life, as AppKit has around each
        // event.
        autoreleasepool(|_| the_quit_event_calls_back(&calls));
        assert_eq!(Arc::strong_count(&calls), 1, "the callback was dropped");
        println!("test quit_requests::the_quit_event_calls_back ... ok");
        println!("test quit_requests::dropping_removes_the_handler ... ok");
        autoreleasepool(|_| a_callback_may_drop_its_requests());
        println!("test quit_requests::a_callback_may_drop_its_requests ... ok");
        println!("test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
    }

    /// The quit event is handled; a second install while one is live is
    /// refused and the first keeps the event; after the drop, requests can
    /// be installed again.
    fn one_at_a_time() {
        let first = QuitRequests::install(|_| {}).expect("installed on the main thread");
        assert_eq!(dispatch(b"quit"), (0, false), "the event is handled");
        assert!(
            QuitRequests::install(|_| {}).is_none(),
            "a second install while one is live"
        );
        assert_eq!(dispatch(b"quit"), (0, false), "the first still has it");
        drop(first);
        assert_eq!(dispatch(b"quit").0, NOT_HANDLED, "the drop removed it");
        let again = QuitRequests::install(|_| {});
        assert!(again.is_some(), "installed again after the drop");
    }

    thread_local! {
        /// Requests a callback reaches without capturing them.
        static HELD: RefCell<Option<QuitRequests>> = const { RefCell::new(None) };
    }

    /// Set when the callback below is dropped.
    static FREED: AtomicBool = AtomicBool::new(false);

    /// Sets [`FREED`] when it drops.
    struct Freed;

    impl Drop for Freed {
        fn drop(&mut self) {
            FREED.store(true, Ordering::Relaxed);
        }
    }

    /// A callback that drops its own requests runs to its end, and is
    /// dropped as its call returns: no pool holds it.
    fn a_callback_may_drop_its_requests() {
        FREED.store(false, Ordering::Relaxed);
        let freed = Freed;
        let requests = QuitRequests::install(move |_| {
            // Held by the callback, so it drops with it.
            std::hint::black_box(&freed);
            HELD.with(|held| drop(held.borrow_mut().take()));
            assert!(
                !FREED.load(Ordering::Relaxed),
                "the callback was dropped while it ran"
            );
        })
        .expect("installed");
        HELD.with(|held| *held.borrow_mut() = Some(requests));
        autoreleasepool(|_| {
            assert_eq!(dispatch(b"quit"), (0, false), "handled");
            assert!(
                HELD.with(|held| held.borrow().is_none()),
                "the callback dropped them"
            );
            assert!(
                FREED.load(Ordering::Relaxed),
                "dropped as its call returned, before the pool drains"
            );
        });
        assert_eq!(dispatch(b"quit").0, NOT_HANDLED, "the handler is gone");
    }

    /// Install the requests counting into `calls`, drive the quit event,
    /// and drop them.
    fn the_quit_event_calls_back(calls: &Arc<AtomicUsize>) {
        let counted = Arc::clone(calls);
        let kinds = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&kinds);
        let requests = QuitRequests::install(move |kind| {
            counted.fetch_add(1, Ordering::Relaxed);
            seen.lock().expect("not poisoned").push(kind);
        })
        .expect("installed on the main thread");
        let count = || calls.load(Ordering::Relaxed);
        let last = || kinds.lock().expect("not poisoned").last().copied();

        // The quit Apple Event: handled, with no error in the reply (a
        // logout reads one as the app refusing), once.
        assert_eq!(dispatch(b"quit"), (0, false), "the quit event is handled");
        assert_eq!(count(), 1);
        assert_eq!(last(), Some(QuitKind::Quit), "no quit reason: the user's");
        // The controls: the reply check sees an error a handler writes, and
        // an event of another id is not the target's.
        assert_eq!(dispatch_refused(), (0, true), "a refusal is seen");
        assert_eq!(dispatch(b"kuix"), (NOT_HANDLED, false));
        assert_eq!(count(), 1);

        // Why: a logout, a restart or a shutdown is the system's (each with
        // its dialog or not), whether the reason is a type code or an
        // enumerated one; another reason is the user's.
        for shape in [Shape::Type, Shape::Enum] {
            for why in [b"logo", b"rlgo", b"rrst", b"rest", b"rsdn", b"shut"] {
                assert_eq!(
                    dispatch_why(b"quit", Some((why, shape))),
                    (0, false),
                    "handled"
                );
                assert_eq!(last(), Some(QuitKind::System), "{why:?} {shape:?}");
            }
            assert_eq!(dispatch_why(b"quit", Some((b"kuiz", shape))), (0, false));
            assert_eq!(last(), Some(QuitKind::Quit), "another reason, {shape:?}");
        }
        assert_eq!(count(), 15);

        // Dropped: the event has no handler, and the callback is gone.
        drop(requests);
        assert_eq!(dispatch(b"quit").0, NOT_HANDLED, "the handler is removed");
        assert_eq!(count(), 15);
    }
}
