//! A window that says how it ended (A2), with a minimum and a maximum
//! size (A1).
//!
//! `cargo run -p kui-app --release --example quit`
//!
//! It opens a resizable, empty window of 480 x 360 points that the user can
//! resize between 320 x 240 and 960 x 720, and prints
//! `run returned: Ok(())` once [`run`] has returned. Every way out should
//! print it: the close button, ⌘Q, the Dock's Quit, the app switcher's ⌘Q,
//! a logout, a restart or a shutdown. A process that AppKit ended from
//! inside `run` prints nothing.
//!
//! With `-- --quit-event`, it also sends itself a logout's quit Apple Event
//! two seconds after it starts, from another thread, as the system does at
//! a logout, so that path is checked without logging out.

use std::process::ExitCode;

use kui_app::{WindowOptions, run};
use kui_core::phase::Body;
use kui_types::{Color, Size};

/// The window's content: nothing but its background.
struct Blank;

impl Body for Blank {}

fn main() -> ExitCode {
    if std::env::args().any(|arg| arg == "--quit-event") {
        send_quit_event_later(std::time::Duration::from_secs(2));
    }
    let options = WindowOptions {
        title: "kui: quit".to_owned(),
        size: Size::new(480.0, 360.0),
        min_size: Some(Size::new(320.0, 240.0)),
        max_size: Some(Size::new(960.0, 720.0)),
        resizable: true,
        background: Color::rgb(24, 24, 28),
        ..WindowOptions::default()
    };
    let ran = run(options, |_| Blank);
    println!("run returned: {ran:?}");
    if ran.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Send this process `'aevt'`/`'quit'` with a logout's reason after
/// `after`, from a thread of its own.
#[cfg(target_os = "macos")]
fn send_quit_event_later(after: std::time::Duration) {
    use objc2_06::rc::Retained;
    use objc2_06::runtime::AnyObject;
    use objc2_06::{class, msg_send};

    let code = |four: &[u8; 4]| u32::from_be_bytes(*four);
    std::thread::spawn(move || {
        std::thread::sleep(after);
        let descriptor = class!(NSAppleEventDescriptor);
        // SAFETY: Foundation's methods with their signatures: the event
        // codes, keyword and enum are `u32` codes, `AEReturnID` is an `i16`
        // (-1, kAutoGenerateReturnID), `AETransactionID` an `i32` (0,
        // kAnyTransactionID), the options an `NSUInteger` (1, kAENoReply),
        // the timeout seconds and the error out-pointer may be null. Apple
        // events may be sent from any thread.
        let sent: Option<Retained<AnyObject>> = unsafe {
            let target: Retained<AnyObject> = msg_send![descriptor, currentProcessDescriptor];
            let event: Retained<AnyObject> = msg_send![
                descriptor,
                appleEventWithEventClass: code(b"aevt"),
                eventID: code(b"quit"),
                targetDescriptor: &*target,
                returnID: -1_i16,
                transactionID: 0_i32
            ];
            let reason: Retained<AnyObject> =
                msg_send![descriptor, descriptorWithEnumCode: code(b"logo")];
            let _: () = msg_send![&*event, setParamDescriptor: &*reason, forKeyword: code(b"why?")];
            msg_send![
                &*event,
                sendEventWithOptions: 1_usize,
                timeout: 5.0_f64,
                error: std::ptr::null_mut::<*mut AnyObject>()
            ]
        };
        eprintln!("quit event sent: {}", sent.is_some());
    });
}

/// Off macOS there is no Apple Event to send.
#[cfg(not(target_os = "macos"))]
fn send_quit_event_later(_after: std::time::Duration) {
    eprintln!("--quit-event: macOS only");
}
