//! A window that says how it ended, with a minimum and a maximum size.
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
//! two seconds after its window opens, from another thread, as the system
//! does at a logout, so that path is checked without logging out. It waits
//! for the reply and prints whether it carries an error: a logout reads
//! one as the app refusing to quit. A window closed before then sends
//! nothing.

use std::process::ExitCode;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use kui_app::{WindowOptions, run};
use kui_core::phase::Body;
use kui_types::{Color, Size};

/// The window's content: nothing but its background.
struct Blank;

impl Body for Blank {}

fn main() -> ExitCode {
    let quit_event = std::env::args().any(|arg| arg == "--quit-event");
    let options = WindowOptions {
        title: "kui: quit".to_owned(),
        size: Size::new(480.0, 360.0),
        min_size: Some(Size::new(320.0, 240.0)),
        max_size: Some(Size::new(960.0, 720.0)),
        resizable: true,
        background: Color::rgb(24, 24, 28),
        ..WindowOptions::default()
    };
    // `root` runs as the window opens, after the quit requests are
    // installed. The sender waits on `stop`, which is dropped once `run`
    // has returned: a wait not yet over then ends with nothing sent.
    let (stop, stopped) = channel::<()>();
    let sender = Arc::new(Mutex::new(None));
    let started = Arc::clone(&sender);
    let ran = run(options, move |_| {
        if quit_event {
            let thread = send_quit_event_later(Duration::from_secs(2), stopped);
            *started.lock().expect("not poisoned") = Some(thread);
        }
        Blank
    });
    drop(stop);
    // The sender prints the reply; wait for it (its send times out after
    // 5 s) so the line is not lost to the process ending.
    let thread = sender.lock().expect("not poisoned").take();
    if let Some(thread) = thread {
        let _ = thread.join();
    }
    println!("run returned: {ran:?}");
    if ran.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Send this process `'aevt'`/`'quit'` with a logout's reason after
/// `after`, unless `stopped` hangs up first, from a thread of its own,
/// which it returns.
#[cfg(target_os = "macos")]
fn send_quit_event_later(after: Duration, stopped: Receiver<()>) -> JoinHandle<()> {
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::AnyObject;
    use objc2_06::{class, msg_send};

    let code = |four: &[u8; 4]| u32::from_be_bytes(*four);
    std::thread::spawn(move || {
        if !matches!(stopped.recv_timeout(after), Err(RecvTimeoutError::Timeout)) {
            return;
        }
        autoreleasepool(|_| {
            let descriptor = class!(NSAppleEventDescriptor);
            // The process by its id, as another process (loginwindow) names
            // it: the event then comes through the main thread's run loop.
            let pid = i32::try_from(std::process::id()).expect("a pid_t");
            // SAFETY: Foundation's methods with their signatures: the pid
            // is a `pid_t` (`i32`), the event codes, keyword and enum are
            // `u32` codes, `AEReturnID` is an `i16` (-1,
            // kAutoGenerateReturnID), `AETransactionID` an `i32` (0,
            // kAnyTransactionID), the options an `NSUInteger` (3,
            // kAEWaitReply), the timeout in seconds, and the error
            // out-pointer may be null. Apple events may be sent from any
            // thread.
            let reply: Option<Retained<AnyObject>> = unsafe {
                let target: Retained<AnyObject> =
                    msg_send![descriptor, descriptorWithProcessIdentifier: pid];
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
                let _: () =
                    msg_send![&*event, setParamDescriptor: &*reason, forKeyword: code(b"why?")];
                msg_send![
                    &*event,
                    sendEventWithOptions: 3_usize,
                    timeout: 5.0_f64,
                    error: std::ptr::null_mut::<*mut AnyObject>()
                ]
            };
            // SAFETY: the descriptor's method: a keyword (`u32`) in, a
            // descriptor or nil out.
            let error: Option<Retained<AnyObject>> = reply.as_ref().and_then(|reply| unsafe {
                msg_send![&**reply, paramDescriptorForKeyword: code(b"errn")]
            });
            eprintln!(
                "quit event replied: {}, with an error: {}",
                reply.is_some(),
                error.is_some()
            );
        });
    })
}

/// Off macOS there is no Apple Event to send: the thread says so.
#[cfg(not(target_os = "macos"))]
fn send_quit_event_later(_after: Duration, _stopped: Receiver<()>) -> JoinHandle<()> {
    std::thread::spawn(|| eprintln!("--quit-event: macOS only"))
}
