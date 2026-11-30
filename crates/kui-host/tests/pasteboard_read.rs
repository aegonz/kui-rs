//! How long a Paste's read keeps the main thread: a measurement, run by
//! hand, never in the suite:
//! `cargo test -p kui-host --test pasteboard_read -- --ignored --nocapture`.
//!
//! It reads and writes a pasteboard of its own
//! (`pasteboardWithUniqueName`), never the user's, the way arboard reads
//! and writes the general one for `SystemClipboardService`: a write clears
//! the pasteboard and writes one string; a read asks for its items and
//! copies the first one's plain text into a `String`. For each payload it
//! times the first read and the later ones, each split into the
//! pasteboard's answer (the items and the string) and the copy, and one
//! write. A proxy for the app's read: it calls `NSPasteboard` itself, not
//! through `SystemClipboardService` (arboard and its mutex), and its text
//! is ASCII, the cheapest to copy. Its process wrote the text, so no
//! other app is asked for it: what an app that promises its text lazily
//! adds is not measured here (that is a window run's, `kui-app`'s
//! `menu_edit` example).

#![cfg(target_os = "macos")]

use std::time::{Duration, Instant};

use objc2_06::rc::{Retained, autoreleasepool};
use objc2_06::runtime::ProtocolObject;
use objc2_app_kit_03::{NSPasteboard, NSPasteboardTypeString, NSPasteboardWriting};
use objc2_foundation_03::{NSArray, NSString};

/// Clear `board` and write `text`, as arboard's `set_text` does.
fn write(board: &NSPasteboard, text: &str) -> Duration {
    let start = Instant::now();
    autoreleasepool(|_| {
        board.clearContents();
        let string: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
            ProtocolObject::from_retained(NSString::from_str(text));
        assert!(board.writeObjects(&NSArray::from_retained_slice(&[string])));
    });
    start.elapsed()
}

/// `board`'s first item's plain text, as arboard's `get_text` reads it:
/// the time to the pasteboard's answer, the time of the copy into a
/// `String`, and its bytes.
fn read(board: &NSPasteboard) -> (Duration, Duration, usize) {
    autoreleasepool(|_| {
        let start = Instant::now();
        let items = board.pasteboardItems().expect("the items");
        // SAFETY: a static the framework defines, read once it is loaded.
        let kind = unsafe { NSPasteboardTypeString };
        let string = items
            .iter()
            .find_map(|item| item.stringForType(kind))
            .expect("plain text");
        let answered = start.elapsed();
        let copied = Instant::now();
        let text = string.to_string();
        (answered, copied.elapsed(), text.len())
    })
}

fn micros(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e6
}

/// The median and the largest of `samples`, in microseconds.
fn spread(mut samples: Vec<f64>) -> (f64, f64) {
    samples.sort_by(f64::total_cmp);
    (samples[samples.len() / 2], samples[samples.len() - 1])
}

#[test]
#[ignore = "a measurement, run by hand with --ignored --nocapture"]
fn a_pastes_read_times() {
    let made = Instant::now();
    let board = NSPasteboard::pasteboardWithUniqueName();
    println!(
        "pasteboard made: {:.0} us (the process's first call to the server)",
        micros(made.elapsed())
    );
    for bytes in [16, 10 << 10, 1 << 20, 8 << 20] {
        let text = "k".repeat(bytes);
        let wrote = write(&board, &text);
        let (first, first_copy, got) = read(&board);
        assert_eq!(got, bytes);
        let (mut answers, mut copies) = (Vec::new(), Vec::new());
        for _ in 0..21 {
            let (answer, copy, got) = read(&board);
            assert_eq!(got, bytes);
            answers.push(micros(answer));
            copies.push(micros(copy));
        }
        let (answer, answer_max) = spread(answers);
        let (copy, copy_max) = spread(copies);
        println!(
            "{bytes:>8} B: write {:.0} us; first read {:.0} + copy {:.0} us; \
             later reads {answer:.0} (max {answer_max:.0}) + copy {copy:.0} \
             (max {copy_max:.0}) us",
            micros(wrote),
            micros(first),
            micros(first_copy),
        );
    }
    board.clearContents();
    // SAFETY: `releaseGlobally` takes no argument and returns nothing; the
    // pasteboard is this test's own, and nothing uses it after.
    unsafe {
        let () = objc2_06::msg_send![&*board, releaseGlobally];
    }
}
