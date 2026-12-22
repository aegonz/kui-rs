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
//!   a list longer than the limit (cut to it, the rest counted), a list
//!   with things that are no files, and a list of nothing are handled as
//!   the route's rules say;
//! - a second install while one is live is refused; the drop removes both
//!   handlers, and a later install works again.
//!
//! One check mounts small disk images, so it runs only by hand:
//! `cargo test -p kui-host --test app_events -- --ignored`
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
    use std::ffi::{OsStr, c_void};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use kui_host::app::app_events::{AppEvent, MAX_FILE_URL_BYTES, MAX_FILES, MAX_URL_BYTES};
    use kui_host::app::host_seam::ProcessExecutor;
    use kui_host::app::ime_slot::ImeWake;
    use kui_types::files::{FileRef, Files};
    use kui_types::host::HostJob;
    use objc2_06::rc::{Allocated, Retained, autoreleasepool};
    use objc2_06::runtime::{AnyClass, AnyObject, Sel};
    use objc2_06::{MainThreadMarker, class, msg_send, sel};
    use objc2_app_kit_03::{NSApplication, NSApplicationActivationPolicy};
    use objc2_foundation_03::{NSAppleEventManager, NSError, NSString, NSURL};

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
        open_items(paths.iter().map(|path| file_descriptor(path)))
    }

    /// An open-documents event whose direct object is the list of `items`.
    fn open_items(items: impl IntoIterator<Item = Retained<AnyObject>>) -> Retained<AnyObject> {
        let event = apple_event(b"aevt", b"odoc");
        // SAFETY: Foundation's class method: an empty list descriptor.
        let list: Retained<AnyObject> =
            unsafe { msg_send![class!(NSAppleEventDescriptor), listDescriptor] };
        for item in items {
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

    /// A bookmark of the file at `path`, which is there.
    fn bookmark_of(path: &Path) -> Retained<AnyObject> {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: Foundation's method, with its signature: no options (an
        // `NSUInteger`), no keys, no base URL and no wish for the error in,
        // the bookmark's data or nil out.
        let data: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &*url,
                bookmarkDataWithOptions: 0_usize,
                includingResourceValuesForKeys: None::<&AnyObject>,
                relativeToURL: None::<&NSURL>,
                error: None::<&mut Option<Retained<NSError>>>
            ]
        };
        data.expect("a bookmark of a file that is there")
    }

    /// An alias of the file at `path`, which is there: what a script sends.
    fn alias(path: &Path) -> Retained<AnyObject> {
        let source = format!("(POSIX file \"{}\") as alias", path.display());
        let source = NSString::from_str(&source);
        // SAFETY: Foundation's methods, each with its signature: a script's
        // text in, the script out; no wish for the error in, its result, a
        // descriptor, or nil out.
        let made: Option<Retained<AnyObject>> = unsafe {
            let script: Allocated<AnyObject> = msg_send![class!(NSAppleScript), alloc];
            let script: Retained<AnyObject> = msg_send![script, initWithSource: &*source];
            msg_send![&*script, executeAndReturnError: None::<&mut Option<Retained<AnyObject>>>]
        };
        made.expect("an alias of a file that is there")
    }

    /// `data`, an `NSData`, as an item of the type `kind`.
    fn item(kind: &[u8; 4], data: &AnyObject) -> Retained<AnyObject> {
        // SAFETY: Foundation's class method, with its signature: a type (a
        // `u32` code) and the data in, a descriptor out.
        unsafe {
            msg_send![
                class!(NSAppleEventDescriptor),
                descriptorWithDescriptorType: u32::from_be_bytes(*kind),
                data: data
            ]
        }
    }

    /// The bytes of `item`.
    fn bytes_of(item: &AnyObject) -> Vec<u8> {
        // SAFETY: a descriptor's `data` and an `NSData`'s `length` and
        // `bytes`: no arguments, the data, how many bytes it has and where
        // they start; copied while the data lives.
        unsafe {
            let data: Retained<AnyObject> = msg_send![item, data];
            let length: usize = msg_send![&*data, length];
            let bytes: *const c_void = msg_send![&*data, bytes];
            std::slice::from_raw_parts(bytes.cast::<u8>(), length).to_vec()
        }
    }

    /// The alias `record` as the data of a bookmark.
    fn alias_in_a_bookmark(record: &[u8]) -> Retained<AnyObject> {
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFURLCreateBookmarkDataFromAliasRecord(
                allocator: *const c_void,
                alias: *const AnyObject,
            ) -> *mut AnyObject;
        }
        let record = data(record);
        // SAFETY: the default allocator and an `NSData`, which is a `CFData`;
        // the caller owns what comes back, a `CFData` or NULL.
        let made = unsafe {
            Retained::from_raw(CFURLCreateBookmarkDataFromAliasRecord(
                std::ptr::null(),
                &raw const *record,
            ))
        };
        made.expect("a bookmark of a whole alias")
    }

    /// `bytes` as an `NSData`.
    fn data(bytes: &[u8]) -> Retained<AnyObject> {
        // SAFETY: Foundation's class method, with its signature: a pointer to
        // `bytes.len()` bytes, copied into the data.
        unsafe {
            msg_send![
                class!(NSData),
                dataWithBytes: bytes.as_ptr().cast::<c_void>(),
                length: bytes.len()
            ]
        }
    }

    /// A text. The system would read it as an old path with colons, and make
    /// it the file "/no file".
    fn word() -> Retained<AnyObject> {
        let word = NSString::from_str("no file");
        // SAFETY: Foundation's class method, with its signature: a string
        // in, a descriptor out.
        unsafe { msg_send![class!(NSAppleEventDescriptor), descriptorWithString: &*word] }
    }

    /// A web address, sent as if it were a file's.
    fn web_address() -> Retained<AnyObject> {
        item(b"furl", &data(b"https://a.example/tmp/second.txt"))
    }

    /// The files at `paths`, none refused.
    fn files_at(paths: &[PathBuf]) -> Files {
        paths.iter().map(FileRef::at).collect()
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
        if std::env::args().any(|argument| argument == "--ignored") {
            autoreleasepool(|_| a_file_on_another_disk_is_that_file());
            println!("test app_events::a_file_on_another_disk_is_that_file ... ok");
            println!("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out");
            return;
        }
        autoreleasepool(|_| the_events_reach_the_route(&app));
        autoreleasepool(|_| one_at_a_time());
        println!("test app_events::one_at_a_time ... ok");
        println!("test app_events::a_file_on_another_disk_is_that_file ... ignored");
        println!("test result: ok. 5 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out");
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
                AppEvent::OpenFiles(files_at(&received)),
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
                AppEvent::OpenFiles(files_at(&received[..1])),
                AppEvent::OpenUrl("kuiproof://running".to_owned()),
            ],
            "after finishLaunching, both still reach the route"
        );
        println!("test app_events::they_still_do_after_finish_launching ... ok");

        // The limits: no direct object is nothing, and so is a string with
        // no UTF-8 form (a lone surrogate); a URL over the limit is
        // dropped, one at it kept; a long list keeps its first files and
        // counts the rest.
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
                AppEvent::OpenFiles(Files {
                    files: files_at(&many[..MAX_FILES]).files,
                    refused: 2,
                }),
            ]
        );
        assert_eq!(executor.app_events().dropped(), 0);
        println!("test app_events::the_limits_hold ... ok");
        what_is_no_file_is_counted(&executor, &seen);
        println!("test app_events::what_is_no_file_is_counted ... ok");
        drop(installed);
    }

    /// What an open event holds beside files, on the install above. A text, a
    /// web address and a folder are counted, and the files between them, sent
    /// as a URL, a bookmark and an alias, still arrive. An empty list and a
    /// descriptor of nothing are nothing at all; a single text and a single
    /// folder are one refused each, and so is every damaged item.
    fn what_is_no_file_is_counted(executor: &ProcessExecutor, seen: &Seen) {
        let second = PathBuf::from("/tmp/second.txt");
        let here = std::env::current_exe().expect("this program's file");
        let here = here.canonicalize().expect("its real path");
        let one_refused = Files {
            files: Vec::new(),
            refused: 1,
        };
        let mixed = [
            word(),
            web_address(),
            file_descriptor(&second),
            item(b"bmrk", &bookmark_of(&here)),
            alias(&here),
            file_descriptor(Path::new("/usr")),
            alias(Path::new("/usr")),
        ];
        assert_eq!(dispatch(&open_items(mixed)), (0, false));
        assert_eq!(dispatch(&open_documents(&[])), (0, false));
        let nothing = apple_event(b"aevt", b"odoc");
        // SAFETY: Foundation's class method: a descriptor of nothing.
        let null: Retained<AnyObject> =
            unsafe { msg_send![class!(NSAppleEventDescriptor), nullDescriptor] };
        set_direct(&nothing, &null);
        assert_eq!(dispatch(&nothing), (0, false));
        // Nothing, zeroes and a text in the place of each kind of file; an
        // alias whose size is wrong; one sent as a bookmark; and an address
        // of a file that is there, over the limit.
        let damaged = [b"furl", b"bmrk", b"alis"].into_iter().flat_map(|kind| {
            [&b""[..], &[0; 80], b"no file"].map(|bytes| item(kind, &data(bytes)))
        });
        let good = bytes_of(&alias(&here));
        let mut alias_of_a_wrong_size = good.clone();
        alias_of_a_wrong_size[4] = 0xff;
        let long_url = format!(
            "file://{}?{}",
            here.display(),
            "a".repeat(MAX_FILE_URL_BYTES)
        );
        let mut long_bookmark = bytes_of(&item(b"bmrk", &bookmark_of(&here)));
        long_bookmark.resize(MAX_URL_BYTES + 1, 0);
        let damaged = damaged.chain([
            item(b"alis", &data(&alias_of_a_wrong_size)),
            item(b"bmrk", &alias_in_a_bookmark(&good)),
            item(b"furl", &data(long_url.as_bytes())),
            item(b"bmrk", &data(&long_bookmark)),
        ]);
        assert_eq!(dispatch(&open_items(damaged)), (0, false));
        let one_word = apple_event(b"aevt", b"odoc");
        set_direct(&one_word, &word());
        assert_eq!(dispatch(&one_word), (0, false));
        assert_eq!(dispatch(&open_document(Path::new("/usr"))), (0, false));
        executor.drain();
        assert_eq!(
            taken(seen),
            [
                AppEvent::OpenFiles(Files {
                    files: files_at(&[second, here.clone(), here]).files,
                    refused: 4,
                }),
                AppEvent::OpenFiles(Files {
                    files: Vec::new(),
                    refused: 13,
                }),
                AppEvent::OpenFiles(one_refused.clone()),
                AppEvent::OpenFiles(one_refused),
            ]
        );
    }

    /// Disk images, each mounted by its own name in a folder of this test's
    /// and not shown in the Finder. The drop takes them out, a failed
    /// check's too. A killed process leaves them. A disk that cannot be taken
    /// out stays, and the check then fails.
    struct Disks {
        folder: PathBuf,
        made: usize,
    }

    impl Disks {
        fn new() -> Self {
            let folder = format!("kui-app-events-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            std::fs::create_dir_all(folder.join("disks")).expect("a folder");
            Self {
                folder: folder.canonicalize().expect("its real path"),
                made: 0,
            }
        }

        fn hdiutil(arguments: &[&OsStr]) {
            let run = Command::new("/usr/bin/hdiutil").args(arguments).output();
            let run = run.expect("hdiutil runs");
            assert!(run.status.success(), "hdiutil {arguments:?}: {run:?}");
        }

        /// A new disk called `name`, with one file on it. Returns the file.
        fn mount(&mut self, name: &str) -> PathBuf {
            let image = self.folder.join(format!("{}.dmg", self.made));
            self.made += 1;
            let (image, disks) = (image.as_os_str(), self.folder.join("disks"));
            Self::hdiutil(
                &["create", "-size", "2m", "-fs", "APFS", "-volname", name]
                    .map(OsStr::new)
                    .into_iter()
                    .chain([image])
                    .collect::<Vec<_>>(),
            );
            let [attach, hidden, under] = ["attach", "-nobrowse", "-mountroot"].map(OsStr::new);
            Self::hdiutil(&[attach, hidden, under, disks.as_os_str(), image]);
            let file = disks.join(name).join("July.csv");
            std::fs::write(&file, "a").expect("the disk is mounted by its name");
            file
        }

        fn take_out(disk: &Path) {
            let [detach, force] = ["detach", "-force"].map(OsStr::new);
            Self::hdiutil(&[detach, force, disk.as_os_str()]);
        }
    }

    impl Drop for Disks {
        fn drop(&mut self) {
            // By what is there, not by what was asked for. No panic here: one
            // may be on its way already.
            let folder = self.folder.join("disks");
            for disk in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                let run = Command::new("/usr/bin/hdiutil")
                    .args(["detach", "-force"])
                    .arg(disk.path())
                    .output();
                if !run.is_ok_and(|run| run.status.success()) {
                    eprintln!("still mounted: {}", disk.path().display());
                }
            }
            // Only an empty one goes: nothing is deleted on a disk still there.
            if std::fs::remove_dir(&folder).is_ok() {
                let _ = std::fs::remove_dir_all(&self.folder);
            }
        }
    }

    /// An alias of a file on another disk is that file, whatever the disk is
    /// called. With the disk gone it is refused, and is never the file of the
    /// same path on the startup disk.
    fn a_file_on_another_disk_is_that_file() {
        let (executor, _) = executor();
        let installed = executor.app_events().install();
        let _installed = installed.expect("installed on the main thread");
        let seen = Seen::default();
        let into = Rc::clone(&seen);
        executor
            .app_events()
            .ready(Some(Box::new(move |event| into.borrow_mut().push(event))));
        let mut disks = Disks::new();
        // Two accents: one in two characters, one in a single character, which
        // comes back as two.
        let names = [
            "KUI a b",
            "KUI a:b",
            "KUI cafe\u{301}",
            "KUI \u{fc}",
            "KUI gone",
        ];
        let files = names.map(|name| disks.mount(name));
        let aliases = files.each_ref().map(|file| alias(file));
        Disks::take_out(files[4].parent().expect("its disk"));
        assert_eq!(dispatch(&open_items(aliases)), (0, false));
        executor.drain();
        let there = files[..4].iter().map(|file| {
            let path = file.to_str().expect("text").replace('\u{fc}', "u\u{308}");
            FileRef::at(path)
        });
        assert_eq!(
            taken(&seen),
            [AppEvent::OpenFiles(Files {
                files: there.collect(),
                refused: 1,
            })]
        );
        let folder = disks.folder.clone();
        drop(disks);
        assert!(!folder.exists(), "every disk is out");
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
