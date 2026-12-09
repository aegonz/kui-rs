//! The bundle probe: three questions a bundled KUI app must have answered
//! before the app-event route and the Keychain seam are written (the
//! host-seam design, roadmap 1.11). Bundle it with the dev bundle tool,
//! which reads the `kuiprobe` scheme and the Local Network text from
//! kui-host's `Cargo.toml`:
//!
//! ```text
//! cargo kui-bundle -p kui-host --example bundle_probe
//! ```
//!
//! - `url` (the default, so `open -a <bundle> 'kuiprobe://launch'` runs it):
//!   winit's event loop, made as KUI's runner makes it, with a GetURL Apple
//!   Event handler installed directly before `run_app`, from a one-shot
//!   `NSApplicationWillFinishLaunchingNotification` observer, or both
//!   (`--install direct|will-finish|both`). Each install has its own
//!   selector, so every URL logged names the install that caught it. The
//!   probe quits `--for` seconds (default 5) after launching; a second
//!   `open` in that time shows how a URL reaches a running app.
//! - `keychain store|read|delete|cycle`: one login-keychain item under the
//!   service `org.kui.proof.keychain`, through Security's `SecItem` calls,
//!   each timed (a call that waited on a prompt takes seconds).
//! - `lan <host:port> [--tries N] [--every S]`: one HTTP request to a LAN
//!   host (more with `--tries`, to see a request fail while a Local Network
//!   prompt is up and pass once it is answered).
//!
//! Every line goes to stderr and to `bundle_probe.log` beside the `.app`
//! (an app opened through LaunchServices has no terminal), a panic
//! included: a log that starts and never ends, or holds a `--- PANIC` line,
//! is a defect of the probe, not an answer. A build stamp,
//! `KUI_PROBE_BUILD` at compile time, is in every line and in the binary:
//! rebuilding with another stamp changes the code signature, as an edit
//! would.
//!
//! The Security link sits in this example, not in kui-host's sources: the
//! seam's own link comes with the Keychain seam.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    mac::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("bundle_probe: macOS only (it asks macOS's LaunchServices, Keychain and network)");
}

#[cfg(target_os = "macos")]
mod mac {
    use std::fs::{File, OpenOptions};
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    /// The build stamp: set `KUI_PROBE_BUILD` when building to change the
    /// binary, and so its ad hoc signature, without editing a file.
    pub const BUILD: &str = match option_env!("KUI_PROBE_BUILD") {
        Some(stamp) => stamp,
        None => "0",
    };

    static START: OnceLock<Instant> = OnceLock::new();
    static LOG: Mutex<Option<File>> = Mutex::new(None);

    /// One line to stderr and to the log file, stamped with the time since
    /// the probe started, its pid and its build.
    pub fn log(line: &str) {
        let at = START.get_or_init(Instant::now).elapsed().as_millis();
        let text = format!("t={at}ms pid={} build={BUILD} {line}", std::process::id());
        eprintln!("{text}");
        if let Some(file) = LOG.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            let _ = writeln!(file, "{text}");
        }
    }

    /// The log file: `bundle_probe.log` in the folder holding the `.app`,
    /// or beside the executable when it runs outside a bundle.
    fn log_path() -> PathBuf {
        let exe = std::env::current_exe().unwrap_or_default();
        let bundle = exe
            .ancestors()
            .nth(3)
            .filter(|app| app.extension().is_some_and(|e| e == "app"));
        let folder = bundle.map_or_else(|| exe.parent(), std::path::Path::parent);
        folder
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("bundle_probe.log")
    }

    pub fn main() -> ExitCode {
        START.get_or_init(Instant::now);
        let path = log_path();
        match OpenOptions::new().create(true).append(true).open(&path) {
            Ok(file) => *LOG.lock().unwrap_or_else(PoisonError::into_inner) = Some(file),
            Err(e) => eprintln!("bundle_probe: no log file at {}: {e}", path.display()),
        }
        // `open` drops the app's stderr, so a panic (objc2 checks each
        // message's types in a debug build) must reach the log too.
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log(&format!("--- PANIC: {info}"));
            default_hook(info);
        }));
        let args: Vec<String> = std::env::args().skip(1).collect();
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        log(&format!(
            "--- start (unix ms {wall}) exe={} args={args:?} log={}",
            std::env::current_exe().unwrap_or_default().display(),
            path.display()
        ));
        let (mode, rest) = args
            .split_first()
            .map_or(("url", &[][..]), |(mode, rest)| (mode.as_str(), rest));
        let result = match mode {
            "url" => url::run(rest),
            "keychain" => keychain::run(rest),
            "lan" => lan::run(rest),
            other => Err(format!(
                "unknown mode `{other}`: url [--install direct|will-finish|both] [--for <s>], \
                 keychain store|read|delete|cycle, lan <host:port> [--tries N] [--every S]"
            )),
        };
        match result {
            Ok(()) => {
                log("--- end: ok");
                ExitCode::SUCCESS
            }
            Err(why) => {
                log(&format!("--- end: {why}"));
                ExitCode::FAILURE
            }
        }
    }

    /// The value after `flag` in `args`, parsed, or `default`.
    fn flag<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> Result<T, String> {
        match args.iter().position(|a| a == name) {
            None => Ok(default),
            Some(at) => args
                .get(at + 1)
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| format!("`{name}` needs a value")),
        }
    }

    /// `text` from its UTF-16 units, each lone surrogate as U+FFFD. An
    /// Apple Event may carry one, and objc2's conversion (`to_string`)
    /// slices the NULL `UTF8String` of a string with no UTF-8 form: an
    /// abort in a dev build (kui-host reads its own through
    /// `ns_string::utf8_of`, which an example cannot call). The strings
    /// here are short: one message a unit is cheap.
    fn lossy(text: &objc2_foundation_03::NSString) -> String {
        let units: Vec<u16> = (0..text.length())
            .map(|at| text.characterAtIndex(at))
            .collect();
        String::from_utf16_lossy(&units)
    }

    /// Question 1: does a launch URL reach a handler installed from
    /// WillFinishLaunching (or directly), and once?
    mod url {
        use std::sync::OnceLock;
        use std::time::{Duration, Instant};

        use objc2_06::rc::Retained;
        use objc2_06::runtime::{AnyObject, NSObjectProtocol, Sel};
        use objc2_06::{AnyThread, define_class, msg_send, sel};
        use objc2_app_kit_03::NSApplicationWillFinishLaunchingNotification;
        use objc2_foundation_03::{NSAppleEventManager, NSNotificationCenter, NSObject, NSString};
        use winit::application::ApplicationHandler;
        use winit::event::{StartCause, WindowEvent};
        use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
        use winit::platform::macos::EventLoopBuilderExtMacOS as _;
        use winit::window::WindowId;

        use super::{AtomicUsize, Ordering, flag, log, lossy};

        /// `kInternetEventClass` and `kAEGetURL`, both `'GURL'`.
        const GET_URL: u32 = u32::from_be_bytes(*b"GURL");
        /// `keyDirectObject`, `'----'`: the event's URL string.
        const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

        /// URLs received so far.
        static URLS: AtomicUsize = AtomicUsize::new(0);
        /// Whether the observer installs the handler.
        static INSTALL_ON_WILL_FINISH: OnceLock<bool> = OnceLock::new();

        define_class!(
            // SAFETY: NSObject has no subclassing requirements. The target
            // has no state: its methods log what they are given.
            #[unsafe(super(NSObject))]
            #[name = "KuiBundleProbeTarget"]
            struct Target;

            unsafe impl NSObjectProtocol for Target {}

            impl Target {
                /// The handler as installed before `run_app`.
                #[unsafe(method(handleDirect:withReplyEvent:))]
                fn direct(&self, event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
                    got_url("direct", event);
                }

                /// The handler as installed from WillFinishLaunching.
                #[unsafe(method(handleWillFinish:withReplyEvent:))]
                fn will_finish(&self, event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
                    got_url("will-finish", event);
                }

                /// The WillFinishLaunching notification.
                #[unsafe(method(willFinishLaunching:))]
                fn will_finish_launching(&self, _note: Option<&AnyObject>) {
                    log("NSApplicationWillFinishLaunchingNotification");
                    if INSTALL_ON_WILL_FINISH.get() == Some(&true) {
                        self.install(sel!(handleWillFinish:withReplyEvent:));
                        log("installed the GetURL handler: will-finish (from the notification)");
                    }
                }
            }
        );

        impl Target {
            fn new() -> Retained<Self> {
                let this = Self::alloc().set_ivars(());
                // SAFETY: NSObject's initializer on a fresh allocation.
                unsafe { msg_send![super(this), init] }
            }

            /// Makes `selector` the process's GetURL handler.
            fn install(&self, selector: Sel) {
                let manager = NSAppleEventManager::sharedAppleEventManager();
                // SAFETY: this object implements `selector` with the handler
                // signature (two descriptors, no return); the class and id
                // are `FourCharCode`s. The manager does not retain the
                // handler, which `run` keeps alive until the process ends.
                unsafe {
                    let _: () = msg_send![
                        &*manager,
                        setEventHandler: self,
                        andSelector: selector,
                        forEventClass: GET_URL,
                        andEventID: GET_URL
                    ];
                }
            }
        }

        /// Logs one GetURL event: which install caught it, its number, the URL.
        fn got_url(install: &str, event: Option<&AnyObject>) {
            let n = URLS.fetch_add(1, Ordering::Relaxed) + 1;
            log(&format!("url #{n} via {install}: {}", url_of(event)));
        }

        /// The URL string an event's direct object holds.
        fn url_of(event: Option<&AnyObject>) -> String {
            let Some(event) = event else {
                return "<no event>".to_owned();
            };
            // SAFETY: an Apple Event handler is given an
            // NSAppleEventDescriptor; `paramDescriptorForKeyword:` takes an
            // `AEKeyword` (a `FourCharCode`) and returns a descriptor or nil.
            let descriptor: Option<Retained<AnyObject>> =
                unsafe { msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT] };
            let Some(descriptor) = descriptor else {
                return "<no direct object>".to_owned();
            };
            // SAFETY: `stringValue` returns an NSString or nil.
            let text: Option<Retained<NSString>> = unsafe { msg_send![&*descriptor, stringValue] };
            text.map_or_else(|| "<not a string>".to_owned(), |text| lossy(&text))
        }

        /// Quits `stay` after launching; logs winit's start.
        struct Probe {
            stay: Duration,
        }

        impl ApplicationHandler for Probe {
            fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: StartCause) {
                match cause {
                    StartCause::Init => {
                        log("winit Init (applicationDidFinishLaunching: has run)");
                        event_loop
                            .set_control_flow(ControlFlow::WaitUntil(Instant::now() + self.stay));
                    }
                    StartCause::ResumeTimeReached { .. } => event_loop.exit(),
                    _ => {}
                }
            }

            fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

            fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
        }

        pub fn run(args: &[String]) -> Result<(), String> {
            let install: String = flag(args, "--install", "both".to_owned())?;
            let (direct, will_finish) = match install.as_str() {
                "both" => (true, true),
                "direct" => (true, false),
                "will-finish" => (false, true),
                other => {
                    return Err(format!(
                        "`--install` is direct, will-finish or both, not `{other}`"
                    ));
                }
            };
            let seconds: u64 = flag(args, "--for", 5)?;
            if seconds > 600 {
                return Err("`--for` is at most 600 seconds".to_owned());
            }
            let _ = INSTALL_ON_WILL_FINISH.set(will_finish);
            // The loop as KUI's runner makes it (kui-app `runner.rs`): it
            // makes the shared application with winit's delegate.
            let mut builder = EventLoop::builder();
            builder.with_default_menu(false);
            let event_loop = builder
                .build()
                .map_err(|e| format!("winit's event loop: {e}"))?;
            // Kept alive for the whole run: the manager and the
            // notification centre hold it unretained.
            let target = Target::new();
            if direct {
                target.install(sel!(handleDirect:withReplyEvent:));
                log("installed the GetURL handler: direct (before run_app)");
            }
            if will_finish {
                let center = NSNotificationCenter::defaultCenter();
                // SAFETY: the target implements the selector with a
                // notification argument; the name is AppKit's own constant;
                // the target outlives the run (removed below).
                unsafe {
                    center.addObserver_selector_name_object(
                        &target,
                        sel!(willFinishLaunching:),
                        Some(NSApplicationWillFinishLaunchingNotification),
                        None,
                    );
                }
                log("observing NSApplicationWillFinishLaunchingNotification");
            }
            log(&format!("run_app; quitting {seconds} s after launch"));
            let result = event_loop.run_app(&mut Probe {
                stay: Duration::from_secs(seconds),
            });
            if will_finish {
                // SAFETY: removes the observation added above.
                unsafe { NSNotificationCenter::defaultCenter().removeObserver(&target) };
            }
            log(&format!(
                "loop ended; {} url(s) received",
                URLS.load(Ordering::Relaxed)
            ));
            result.map_err(|e| format!("winit's run_app: {e}"))
        }
    }

    /// Question 2: does a login-keychain item made by one ad hoc build
    /// prompt when another build reads it?
    mod keychain {
        use std::ffi::c_void;
        use std::time::Instant;

        use objc2_06::rc::{Retained, autoreleasepool};
        use objc2_06::runtime::AnyObject;
        use objc2_06::{class, msg_send};
        use objc2_foundation_03::NSString;

        use super::{Duration, log, lossy};

        /// The service of every probe item (host-seam note §4 (f)'s
        /// real-bundle check uses the same).
        const SERVICE: &str = "org.kui.proof.keychain";
        /// The default account.
        const ACCOUNT: &str = "probe";
        /// What `store` writes and `read` expects.
        const SECRET: &[u8] = b"kui probe secret";

        // Security's item calls and the keys they take (`SecItem.h`). The
        // constants are `CFStringRef`s, toll-free bridged to NSString.
        #[link(name = "Security", kind = "framework")]
        unsafe extern "C" {
            static kSecClass: &'static AnyObject;
            static kSecClassGenericPassword: &'static AnyObject;
            static kSecAttrService: &'static AnyObject;
            static kSecAttrAccount: &'static AnyObject;
            static kSecAttrLabel: &'static AnyObject;
            static kSecValueData: &'static AnyObject;
            static kSecReturnData: &'static AnyObject;
            static kSecMatchLimit: &'static AnyObject;
            static kSecMatchLimitOne: &'static AnyObject;
            fn SecItemAdd(attributes: *const AnyObject, result: *mut *mut AnyObject) -> i32;
            fn SecItemCopyMatching(query: *const AnyObject, result: *mut *mut AnyObject) -> i32;
            fn SecItemDelete(query: *const AnyObject) -> i32;
            fn SecCopyErrorMessageString(status: i32, reserved: *const c_void) -> *mut AnyObject;
        }

        /// A dictionary of `pairs`.
        fn dictionary(pairs: &[(&AnyObject, &AnyObject)]) -> Retained<AnyObject> {
            let keys: Vec<*const AnyObject> = pairs
                .iter()
                .map(|(key, _)| std::ptr::from_ref(*key))
                .collect();
            let values: Vec<*const AnyObject> = pairs
                .iter()
                .map(|(_, value)| std::ptr::from_ref(*value))
                .collect();
            // SAFETY: two arrays of `count` non-null objects; the keys are
            // NSStrings (NSCopying).
            unsafe {
                msg_send![
                    class!(NSDictionary),
                    dictionaryWithObjects: values.as_ptr(),
                    forKeys: keys.as_ptr(),
                    count: pairs.len()
                ]
            }
        }

        fn text(value: &str) -> Retained<AnyObject> {
            Retained::into_super(Retained::into_super(NSString::from_str(value)))
        }

        /// The item's identifying attributes, then `more`.
        fn query(account: &str, more: &[(&AnyObject, &AnyObject)]) -> Retained<AnyObject> {
            let service = text(SERVICE);
            let account = text(account);
            // SAFETY: Security's constants, read once linked.
            let mut pairs = unsafe {
                vec![
                    (kSecClass, kSecClassGenericPassword),
                    (kSecAttrService, &*service),
                    (kSecAttrAccount, &*account),
                ]
            };
            pairs.extend_from_slice(more);
            dictionary(&pairs)
        }

        /// A status and Security's text for it.
        fn status_text(status: i32) -> String {
            // SAFETY: returns a new CFString (+1) or NULL.
            let message = unsafe { SecCopyErrorMessageString(status, std::ptr::null()) };
            // SAFETY: a +1 object, now owned by the `Retained`.
            let message = unsafe { Retained::from_raw(message.cast::<NSString>()) };
            let message = message.map_or_else(String::new, |message| lossy(&message));
            format!("OSStatus {status} ({message})")
        }

        /// Times one call and logs its outcome.
        fn timed(what: &str, call: impl FnOnce() -> (i32, String)) -> i32 {
            let started = Instant::now();
            let (status, detail) = call();
            let took = started.elapsed();
            let prompt = if took > Duration::from_secs(1) {
                " (over a second: it likely waited on a prompt)"
            } else {
                ""
            };
            let outcome = if status == 0 {
                "ok".to_owned()
            } else {
                status_text(status)
            };
            log(&format!(
                "keychain {what}: {outcome}{detail}, {} ms{prompt}",
                took.as_millis()
            ));
            status
        }

        fn store(account: &str) -> i32 {
            timed("store", || {
                autoreleasepool(|_| {
                    let label = text("KUI bundle probe");
                    // SAFETY: NSData's class method with a byte pointer and
                    // its length.
                    let data: Retained<AnyObject> = unsafe {
                        msg_send![
                            class!(NSData),
                            dataWithBytes: SECRET.as_ptr().cast::<c_void>(),
                            length: SECRET.len()
                        ]
                    };
                    // SAFETY: Security's constants.
                    let attributes = unsafe {
                        query(
                            account,
                            &[(kSecAttrLabel, &*label), (kSecValueData, &*data)],
                        )
                    };
                    // SAFETY: a valid attributes dictionary; no result asked.
                    let status =
                        unsafe { SecItemAdd(Retained::as_ptr(&attributes), std::ptr::null_mut()) };
                    (status, String::new())
                })
            })
        }

        fn read(account: &str) -> i32 {
            timed("read", || {
                autoreleasepool(|_| {
                    // SAFETY: NSNumber's class method.
                    let yes: Retained<AnyObject> =
                        unsafe { msg_send![class!(NSNumber), numberWithBool: true] };
                    // SAFETY: Security's constants.
                    let query = unsafe {
                        query(
                            account,
                            &[(kSecReturnData, &*yes), (kSecMatchLimit, kSecMatchLimitOne)],
                        )
                    };
                    let mut result: *mut AnyObject = std::ptr::null_mut();
                    // SAFETY: a valid query; `result` receives a +1 CFData.
                    let status =
                        unsafe { SecItemCopyMatching(Retained::as_ptr(&query), &raw mut result) };
                    // SAFETY: a +1 object or NULL, now owned.
                    let data = unsafe { Retained::from_raw(result) };
                    let detail = data.map_or_else(String::new, |data| {
                        // SAFETY: NSData's `bytes` and `length`, read while
                        // `data` lives.
                        let bytes = unsafe {
                            let start: *const c_void = msg_send![&*data, bytes];
                            let len: usize = msg_send![&*data, length];
                            std::slice::from_raw_parts(start.cast::<u8>(), len).to_vec()
                        };
                        if bytes == SECRET {
                            ", the secret matches".to_owned()
                        } else {
                            format!(", the secret DIFFERS ({} bytes)", bytes.len())
                        }
                    });
                    (status, detail)
                })
            })
        }

        fn delete(account: &str) -> i32 {
            timed("delete", || {
                autoreleasepool(|_| {
                    let query = query(account, &[]);
                    // SAFETY: a valid query.
                    (
                        unsafe { SecItemDelete(Retained::as_ptr(&query)) },
                        String::new(),
                    )
                })
            })
        }

        pub fn run(args: &[String]) -> Result<(), String> {
            let account: String = super::flag(args, "--account", ACCOUNT.to_owned())?;
            log(&format!(
                "keychain: the login keychain, service {SERVICE}, account {account}"
            ));
            let statuses = match args.first().map(String::as_str) {
                Some("store") => vec![store(&account)],
                Some("read") => vec![read(&account)],
                Some("delete") => vec![delete(&account)],
                // The real-bundle check of §4 (f): store, read, delete, read
                // again (expect errSecItemNotFound, -25300).
                Some("cycle") => {
                    let mut all = vec![store(&account), read(&account), delete(&account)];
                    let gone = read(&account);
                    all.push(if gone == -25_300 { 0 } else { gone.min(-1) });
                    all
                }
                _ => return Err("keychain store|read|delete|cycle [--account <name>]".to_owned()),
            };
            if statuses.iter().all(|s| *s == 0) {
                Ok(())
            } else {
                Err(format!("keychain: statuses {statuses:?}"))
            }
        }
    }

    /// Question 3: does a request to a LAN host bring up the Local Network
    /// prompt, and again after a rebuild?
    mod lan {
        use std::io::{Read as _, Write as _};
        use std::net::{TcpStream, ToSocketAddrs as _};
        use std::time::Instant;

        use super::{Duration, flag, log};

        const TIMEOUT: Duration = Duration::from_secs(3);

        /// One request: connect, send a plain HTTP/1.0 GET, read the status
        /// line.
        fn request(target: &str, host: &str) -> Result<String, String> {
            let addresses: Vec<_> = target
                .to_socket_addrs()
                .map_err(|e| format!("resolving {target}: {e}"))?
                .collect();
            let address = addresses
                .first()
                .ok_or_else(|| format!("{target} resolved to no address"))?;
            let mut stream = TcpStream::connect_timeout(address, TIMEOUT)
                .map_err(|e| format!("connecting to {address}: {e}"))?;
            stream
                .set_read_timeout(Some(TIMEOUT))
                .map_err(|e| format!("setting the read timeout for {address}: {e}"))?;
            write!(
                stream,
                "GET / HTTP/1.0\r\nHost: {host}\r\nUser-Agent: kui-bundle-probe\r\nConnection: close\r\n\r\n"
            )
            .map_err(|e| format!("sending to {address}: {e}"))?;
            let mut reply = [0_u8; 512];
            let n = stream
                .read(&mut reply)
                .map_err(|e| format!("connected to {address}; reading: {e}"))?;
            let reply = String::from_utf8_lossy(&reply[..n]);
            Ok(format!(
                "connected to {address}; reply {:?}",
                reply.lines().next().unwrap_or("")
            ))
        }

        pub fn run(args: &[String]) -> Result<(), String> {
            let target = args
                .first()
                .filter(|t| !t.starts_with('-'))
                .ok_or("lan <host:port> [--tries N] [--every S]")?;
            let host = target.rsplit_once(':').map_or(target.as_str(), |(h, _)| h);
            let tries: u32 = flag(args, "--tries", 1)?;
            let every: u64 = flag(args, "--every", 1)?;
            for attempt in 1..=tries.max(1) {
                let started = Instant::now();
                let outcome = request(target, host);
                let took = started.elapsed().as_millis();
                match outcome {
                    Ok(text) => {
                        log(&format!("lan try {attempt}/{tries}: ok, {text}, {took} ms"));
                        return Ok(());
                    }
                    Err(why) => log(&format!(
                        "lan try {attempt}/{tries}: FAILED, {why}, {took} ms"
                    )),
                }
                if attempt < tries {
                    std::thread::sleep(Duration::from_secs(every));
                }
            }
            Err(format!("lan: no try of {tries} reached {target}"))
        }
    }
}
